//! `Identity::principals_for` with the real Notes membership provider (PF-22): equal to
//! `principal_for` per person on a fixture with restricted-space memberships, and the statement
//! count (provider included) is the same for one and for twenty-five people.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::principal::{PrincipalKind, Role};
use wrapt_identity::SeedUser;
use wrapt_notes_api::{AddMember, CreateSpace, SpaceKind, SpaceRole};
use wrapt_testkit::statements;

use crate::support::{Fx, user};

const OWNER: u128 = 2;
const EXTRA: u128 = 100;

fn extras() -> Vec<UserId> {
    (0..24).map(|n| user(EXTRA + n)).collect()
}

async fn seed_extras(fx: &Fx) {
    let emails: Vec<String> = (0..24).map(|n| format!("extra{n}@wrapt.example")).collect();
    let handles: Vec<String> = (0..24).map(|n| format!("@extra{n}")).collect();
    let names: Vec<String> = (0..24).map(|n| format!("Fictional extra {n}")).collect();
    let seeds: Vec<SeedUser<'_>> = (0..24usize)
        .map(|n| SeedUser {
            id: user(EXTRA + n as u128),
            email: &emails[n],
            handle: &handles[n],
            display_name: &names[n],
            role: Role::Member,
        })
        .collect();
    fx.identity.seed_users(&seeds).await.unwrap();
}

async fn space(fx: &Fx, name: &str, members: &[UserId]) {
    let cx = fx.cx_of(OWNER).await;
    let space = fx
        .service
        .create_space(
            &cx,
            CreateSpace {
                name: name.to_owned(),
                icon: None,
                kind: SpaceKind::Restricted,
                default_role: None,
                default_agent_policy: None,
                project: None,
            },
        )
        .await
        .unwrap();
    for member in members {
        fx.service
            .add_member(
                &cx,
                space.id,
                AddMember {
                    user_id: *member,
                    role: SpaceRole::Viewer,
                },
            )
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn principals_for_with_the_notes_provider_equals_principal_for_in_constant_statements() {
    let fx = Fx::new().await;
    seed_extras(&fx).await;
    let extra = extras();
    // Two restricted spaces; the extras with an even index are in the first, every third in the
    // second, so some people hold no set at all.
    let first: Vec<UserId> = extra.iter().copied().step_by(2).collect();
    let second: Vec<UserId> = extra.iter().copied().step_by(3).collect();
    space(&fx, "Closed one", &first).await;
    space(&fx, "Closed two", &second).await;

    let mut all: Vec<UserId> = vec![user(OWNER)];
    all.extend(extra.iter().copied());
    assert_eq!(all.len(), 25);

    let many = fx
        .identity
        .principals_for(&all, PrincipalKind::Session)
        .await
        .unwrap();
    let mut with_sets = 0;
    for id in &all {
        let one = fx
            .identity
            .principal_for(*id, PrincipalKind::Session)
            .await
            .unwrap();
        let batch = many[id].clone();
        assert_eq!(
            batch.as_ref().map(|p| p.principal_ids.clone()),
            one.as_ref().map(|p| p.principal_ids.clone()),
            "principal ids of {id}"
        );
        assert_eq!(batch, one, "principal of {id}");
        if batch.is_some_and(|p| p.principal_ids.len() > 1) {
            with_sets += 1;
        }
    }
    assert!(
        with_sets >= 10,
        "the fixture has real memberships: {with_sets}"
    );
    let no_set: Vec<Uuid> = many[&extra[1]].as_ref().unwrap().principal_ids.clone();
    assert_eq!(
        no_set,
        vec![extra[1].as_uuid()],
        "a person in no restricted space"
    );

    let count = |ids: Vec<UserId>| {
        let fx = &fx;
        async move {
            let capture = statements::capture();
            fx.identity
                .principals_for(&ids, PrincipalKind::Session)
                .await
                .unwrap();
            capture
                .finish()
                .into_iter()
                .filter(|s| !s.starts_with("SET SESSION AUTHORIZATION"))
                .count()
        }
    };
    count(vec![extra[0]]).await; // warm the pool
    let one = count(vec![extra[0]]).await;
    let many = count(all).await;
    assert_eq!(one, many, "statements for 1 and 25 people");
}
