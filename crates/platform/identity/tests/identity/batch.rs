//! The batch variants of the per-person lookups (PF-22): `display_names` and `principals_for`
//! cost the same number of statements for one person and for twenty-five, and return what a loop
//! of the single calls returns. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use futures_core::future::BoxFuture;
use sqlx::query;
use support::{Fixture, base_config, fixture, fixture_with, member_cx};
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::principal::{PrincipalKind, Role};
use wrapt_identity::{DirectoryLookupKey, IdentityError, MembershipProvider, SeedUser};
use wrapt_testkit::statements;

const GROUP: Uuid = Uuid::from_u128(0x0192_bbbb_0000_7000_8000_0000_0000_0001);

fn person(n: u128) -> UserId {
    UserId::from_uuid(Uuid::from_u128(
        0x0192_dddd_0000_7000_8000_0000_0000_0000 + n,
    ))
}

/// 25 people: person 1 is a guest, 2 is suspended, 3 to 25 are members. People 4, 5 and 6 are in
/// one group, 5 holds a user grant and 6 a group grant.
async fn seed(f: &Fixture) {
    let emails: Vec<String> = (1..=25).map(|n| format!("p{n}@wrapt.example")).collect();
    let handles: Vec<String> = (1..=25).map(|n| format!("@p{n}")).collect();
    let names: Vec<String> = (1..=25).map(|n| format!("Fictional person {n}")).collect();
    let seeds: Vec<SeedUser<'_>> = (1..=25usize)
        .map(|n| SeedUser {
            id: person(n as u128),
            email: &emails[n - 1],
            handle: &handles[n - 1],
            display_name: &names[n - 1],
            role: if n == 1 { Role::Guest } else { Role::Member },
        })
        .collect();
    f.identity.seed_users(&seeds).await.unwrap();
    let admin = f.test.admin();
    query("UPDATE identity.\"user\" SET status = 'suspended' WHERE id = $1")
        .bind(person(2).as_uuid())
        .execute(admin)
        .await
        .unwrap();
    query("INSERT INTO identity.\"group\" (id, slug, name, source) VALUES ($1, 'g', 'g', 'local')")
        .bind(GROUP)
        .execute(admin)
        .await
        .unwrap();
    for n in [4, 5, 6] {
        query("INSERT INTO identity.group_member VALUES ($1, $2)")
            .bind(GROUP)
            .bind(person(n).as_uuid())
            .execute(admin)
            .await
            .unwrap();
    }
    for (kind, id, class) in [
        ("user", person(5).as_uuid(), "revenue"),
        ("group", GROUP, "crm.pii"),
    ] {
        query(
            "INSERT INTO identity.\"grant\" (id, principal_kind, principal_id, data_class, reason, \
             granted_by, granted_at) VALUES ($1, $2, $3, $4, 'because', $5, now())",
        )
        .bind(Uuid::now_v7())
        .bind(kind)
        .bind(id)
        .bind(class)
        .bind(person(3).as_uuid())
        .execute(admin)
        .await
        .unwrap();
    }
}

/// Without the session setup of a connection the pool opened during the window.
fn settled(statements: Vec<String>) -> Vec<String> {
    statements
        .into_iter()
        .filter(|s| !s.starts_with("SET SESSION AUTHORIZATION"))
        .collect()
}

fn ids(n: usize) -> Vec<UserId> {
    (1..=n as u128).map(person).collect()
}

/// Provider sets that depend on the person; `many` counts batch calls.
struct Sets {
    singles: AtomicUsize,
}

fn set_of(user: UserId) -> Uuid {
    user.as_uuid()
}

impl MembershipProvider for Sets {
    fn sets_for(&self, user: UserId) -> BoxFuture<'_, Result<Vec<Uuid>, IdentityError>> {
        self.singles.fetch_add(1, Ordering::SeqCst);
        // Even-numbered people belong to one set each.
        let sets = if user.as_uuid().as_u128().is_multiple_of(2) {
            vec![set_of(user)]
        } else {
            vec![]
        };
        Box::pin(async move { Ok(sets) })
    }
}

#[tokio::test]
async fn the_default_sets_for_many_loops_sets_for() {
    let provider = Sets {
        singles: AtomicUsize::new(0),
    };
    let users = ids(5);
    let many = provider.sets_for_many(&users).await.unwrap();
    assert_eq!(provider.singles.load(Ordering::SeqCst), 5);
    assert_eq!(many.len(), 5);
    for user in &users {
        assert_eq!(many[user], provider.sets_for(*user).await.unwrap());
    }
}

#[tokio::test]
async fn principals_for_equals_principal_for_per_person() {
    let provider: Arc<dyn MembershipProvider> = Arc::new(Sets {
        singles: AtomicUsize::new(0),
    });
    let f = fixture_with(base_config(), vec![provider]).await;
    seed(&f).await;
    let mut asked = ids(25);
    asked.push(person(3)); // a duplicate
    asked.push(UserId::from_uuid(Uuid::from_u128(0xdead))); // unknown
    let many = f
        .identity
        .principals_for(&asked, PrincipalKind::Pat)
        .await
        .unwrap();
    assert_eq!(many.len(), 26, "one entry per distinct id");
    for user in &asked {
        let one = f
            .identity
            .principal_for(*user, PrincipalKind::Pat)
            .await
            .unwrap();
        let batch = many[user].clone();
        assert_eq!(
            batch.map(normalised),
            one.map(normalised),
            "principal of {user}"
        );
    }
    assert!(many[&person(2)].is_none(), "suspended");
    assert!(
        many[&person(5)]
            .as_ref()
            .unwrap()
            .principal_ids
            .contains(&GROUP)
    );
    assert!(!many[&person(5)].as_ref().unwrap().data_classes.is_empty());
    assert!(!many[&person(6)].as_ref().unwrap().data_classes.is_empty());
}

fn normalised(mut p: wrapt_core::principal::Principal) -> wrapt_core::principal::Principal {
    p.principal_ids.sort();
    p
}

#[tokio::test]
async fn principals_for_costs_the_same_statements_for_one_and_many() {
    let provider: Arc<dyn MembershipProvider> = Arc::new(Sets {
        singles: AtomicUsize::new(0),
    });
    let f = fixture_with(base_config(), vec![provider]).await;
    seed(&f).await;
    let count = |n: usize| {
        let f = &f;
        async move {
            let capture = statements::capture();
            f.identity
                .principals_for(&ids(n), PrincipalKind::Session)
                .await
                .unwrap();
            let stmts = settled(capture.finish());
            (stmts.len(), statements::begin_count(&stmts))
        }
    };
    count(1).await; // warm the pool
    let (one, one_tx) = count(1).await;
    let (many, many_tx) = count(25).await;
    assert_eq!(one, many, "statements");
    assert_eq!(one_tx, 1);
    assert_eq!(many_tx, 1);
}

#[tokio::test]
async fn display_names_equals_the_single_lookup_for_every_viewer() {
    let f = fixture().await;
    seed(&f).await;
    // Members see everyone; the guest sees itself and the people it shares a group with.
    let guest_in_group = f.test.admin().clone();
    query("INSERT INTO identity.group_member VALUES ($1, $2)")
        .bind(GROUP)
        .bind(person(1).as_uuid())
        .execute(&guest_in_group)
        .await
        .unwrap();
    let mut asked = ids(25);
    asked.push(person(7)); // a duplicate
    asked.push(UserId::from_uuid(Uuid::from_u128(0xdead))); // unknown
    for viewer in [person(3), person(1)] {
        let cx = if viewer == person(1) {
            support::cx_with(&f, viewer, Role::Guest, PrincipalKind::Session, Some(60))
        } else {
            member_cx(&f, viewer)
        };
        let many = f.identity.display_names(&cx, &asked).await.unwrap();
        let mut looped = HashMap::new();
        for id in &asked {
            for entry in f
                .identity
                .directory_lookup(&cx, &[DirectoryLookupKey::Id(*id)])
                .await
                .unwrap()
            {
                looped.insert(entry.id, entry);
            }
        }
        assert_eq!(many, looped, "viewer {viewer}");
    }
}

#[tokio::test]
async fn display_names_costs_the_same_statements_for_one_and_many() {
    let f = fixture().await;
    seed(&f).await;
    let cx = member_cx(&f, person(3));
    let count = |n: usize| {
        let (f, cx) = (&f, &cx);
        async move {
            let capture = statements::capture();
            let got = f.identity.display_names(cx, &ids(n)).await.unwrap();
            assert_eq!(got.len(), n);
            settled(capture.finish()).len()
        }
    };
    count(1).await; // warm the pool
    assert_eq!(count(1).await, count(25).await);
    // The empty input costs nothing.
    let capture = statements::capture();
    assert!(f.identity.display_names(&cx, &[]).await.unwrap().is_empty());
    assert!(capture.finish().is_empty());
}

#[tokio::test]
async fn display_names_chunks_over_the_batch_limit_in_one_transaction() {
    let f = fixture().await;
    seed(&f).await;
    let cx = member_cx(&f, person(3));
    let mut asked = ids(25);
    asked.extend((1000..1150u128).map(person)); // 175 distinct ids, 150 unknown
    let capture = statements::capture();
    let got = f.identity.display_names(&cx, &asked).await.unwrap();
    let stmts = settled(capture.finish());
    assert_eq!(got.len(), 25);
    assert_eq!(statements::begin_count(&stmts), 1, "{stmts:#?}");
}
