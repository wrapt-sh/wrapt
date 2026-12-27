//! Principal construction (plan D7). Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;

use sqlx::query;
use support::{FixedSets, Fixture, MAYA, TOM, ZOE, base_config, fixture, fixture_with, seeds};
use uuid::Uuid;
use wrapt_core::Clock;
use wrapt_core::id::UserId;
use wrapt_core::principal::{DataClass, DataClassSet, PrincipalKind, Role, SYSTEM_USER_ID};
use wrapt_core::time::Timestamp;
use wrapt_identity::MembershipProvider;

const G1: Uuid = Uuid::from_u128(0x0192_bbbb_0000_7000_8000_0000_0000_0001);
const G2: Uuid = Uuid::from_u128(0x0192_bbbb_0000_7000_8000_0000_0000_0002);
const SET1: Uuid = Uuid::from_u128(0x0192_cccc_0000_7000_8000_0000_0000_0001);

async fn seeded(f: &Fixture) {
    f.identity.seed_users(&seeds()).await.unwrap();
}

async fn group(f: &Fixture, id: Uuid, slug: &str, members: &[UserId]) {
    query("INSERT INTO identity.\"group\" (id, slug, name, source) VALUES ($1, $2, $2, 'local')")
        .bind(id)
        .bind(slug)
        .execute(f.test.admin())
        .await
        .unwrap();
    for m in members {
        query("INSERT INTO identity.group_member VALUES ($1, $2)")
            .bind(id)
            .bind(m.as_uuid())
            .execute(f.test.admin())
            .await
            .unwrap();
    }
}

/// A grant row; `expires_in` is seconds relative to the fixture clock.
async fn grant(
    f: &Fixture,
    kind: &str,
    principal: Uuid,
    class: &str,
    expires_in: Option<i64>,
    revoked: bool,
) {
    let now = f.clock.now();
    let expires = expires_in.map(|secs| {
        Timestamp::from_jiff(
            now.as_jiff()
                .checked_add(jiff::SignedDuration::from_secs(secs))
                .unwrap(),
        )
    });
    let revoked_at = revoked.then_some(now);
    let revoked_by = revoked.then(|| MAYA.as_uuid());
    query(
        "INSERT INTO identity.\"grant\" (id, principal_kind, principal_id, data_class, reason, \
         granted_by, granted_at, expires_at, revoked_at, revoked_by) \
         VALUES ($1, $2, $3, $4, 'because', $5, $6, $7, $8, $9)",
    )
    .bind(Uuid::now_v7())
    .bind(kind)
    .bind(principal)
    .bind(class)
    .bind(MAYA.as_uuid())
    .bind(now)
    .bind(expires)
    .bind(revoked_at)
    .bind(revoked_by)
    .execute(f.test.admin())
    .await
    .unwrap();
}

fn classes(list: &[DataClass]) -> DataClassSet {
    list.iter().copied().collect()
}

#[tokio::test]
async fn a_plain_member_has_the_user_id_only_and_no_classes() {
    let f = fixture().await;
    seeded(&f).await;
    let p = f
        .identity
        .principal_for(TOM, PrincipalKind::Session)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(p.user_id, TOM);
    assert_eq!(p.role, Role::Member);
    assert_eq!(p.kind, PrincipalKind::Session);
    assert_eq!(p.principal_ids, [TOM.as_uuid()]);
    assert!(p.data_classes.is_empty());
    assert!(p.scopes.is_none());
    assert!(p.agent.is_none());
    assert!(p.auth_time.is_none());
}

#[tokio::test]
async fn the_kind_is_the_callers() {
    let f = fixture().await;
    seeded(&f).await;
    for kind in [PrincipalKind::Pat, PrincipalKind::Session] {
        let p = f.identity.principal_for(MAYA, kind).await.unwrap().unwrap();
        assert_eq!(p.kind, kind);
        assert_eq!(p.role, Role::Admin);
    }
}

#[tokio::test]
async fn an_admin_holds_classes_only_through_grants() {
    let f = fixture().await;
    seeded(&f).await;
    let p = f
        .identity
        .principal_for(MAYA, PrincipalKind::Session)
        .await
        .unwrap()
        .unwrap();
    assert!(p.data_classes.is_empty());
    grant(&f, "user", MAYA.as_uuid(), "revenue", None, false).await;
    let p = f
        .identity
        .principal_for(MAYA, PrincipalKind::Session)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(p.data_classes, classes(&[DataClass::Revenue]));
}

#[tokio::test]
async fn groups_and_membership_sets_join_the_principal_ids() {
    let provider: Arc<dyn MembershipProvider> = Arc::new(FixedSets(vec![SET1, G1]));
    let f = fixture_with(base_config(), vec![provider]).await;
    seeded(&f).await;
    group(&f, G1, "eng", &[TOM, ZOE]).await;
    group(&f, G2, "ops", &[ZOE]).await;

    let tom = f
        .identity
        .principal_for(TOM, PrincipalKind::Session)
        .await
        .unwrap()
        .unwrap();
    // The user first, then the rest sorted and deduplicated (the provider repeated G1).
    assert_eq!(tom.principal_ids[0], TOM.as_uuid());
    let mut rest = tom.principal_ids[1..].to_vec();
    assert_eq!(rest.len(), 2);
    let mut sorted = rest.clone();
    sorted.sort();
    assert_eq!(rest, sorted);
    rest.sort();
    assert_eq!(rest, [G1, SET1]);

    let zoe = f
        .identity
        .principal_for(ZOE, PrincipalKind::Pat)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(zoe.principal_ids.len(), 4);
    for id in [ZOE.as_uuid(), G1, G2, SET1] {
        assert!(zoe.principal_ids.contains(&id));
    }
}

#[tokio::test]
async fn data_classes_come_from_user_and_group_grants() {
    let f = fixture().await;
    seeded(&f).await;
    group(&f, G1, "eng", &[TOM]).await;
    group(&f, G2, "ops", &[ZOE]).await;
    grant(&f, "user", TOM.as_uuid(), "crm.pii", None, false).await;
    grant(&f, "group", G1, "revenue", Some(3600), false).await;
    grant(&f, "group", G2, "secrets", None, false).await; // Tom is not in G2
    grant(&f, "user", ZOE.as_uuid(), "recordings.private", None, false).await;
    // Two grants of one class count once.
    grant(&f, "user", TOM.as_uuid(), "revenue", None, false).await;

    let tom = f
        .identity
        .principal_for(TOM, PrincipalKind::Session)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        tom.data_classes,
        classes(&[DataClass::CrmPii, DataClass::Revenue])
    );
    let zoe = f
        .identity
        .principal_for(ZOE, PrincipalKind::Session)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        zoe.data_classes,
        classes(&[DataClass::Secrets, DataClass::RecordingsPrivate])
    );
}

#[tokio::test]
async fn expired_and_revoked_grants_are_ignored() {
    let f = fixture().await;
    seeded(&f).await;
    grant(&f, "user", TOM.as_uuid(), "revenue", Some(-1), false).await;
    grant(&f, "user", TOM.as_uuid(), "crm.pii", Some(0), false).await; // expires exactly now
    grant(&f, "user", TOM.as_uuid(), "secrets", None, true).await;
    grant(&f, "user", TOM.as_uuid(), "analytics.pii", Some(60), false).await;
    let tom = |f: &Fixture| {
        let identity = f.identity.clone();
        async move {
            identity
                .principal_for(TOM, PrincipalKind::Session)
                .await
                .unwrap()
                .unwrap()
                .data_classes
        }
    };
    assert_eq!(tom(&f).await, classes(&[DataClass::AnalyticsPii]));
    // A grant lapses as the clock moves.
    f.clock.advance(jiff::SignedDuration::from_secs(61));
    assert!(tom(&f).await.is_empty());
}

#[tokio::test]
async fn unknown_inactive_and_system_users_have_no_principal() {
    let f = fixture().await;
    seeded(&f).await;
    assert!(
        f.identity
            .principal_for(UserId::new(), PrincipalKind::Session)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        f.identity
            .principal_for(SYSTEM_USER_ID, PrincipalKind::Session)
            .await
            .unwrap()
            .is_none()
    );
    for status in ["suspended", "deactivated"] {
        query("UPDATE identity.\"user\" SET status = $1 WHERE id = $2")
            .bind(status)
            .bind(TOM.as_uuid())
            .execute(f.test.admin())
            .await
            .unwrap();
        assert!(
            f.identity
                .principal_for(TOM, PrincipalKind::Session)
                .await
                .unwrap()
                .is_none(),
            "{status}"
        );
    }
}

#[tokio::test]
async fn a_failing_membership_provider_fails_the_call() {
    struct Broken;
    impl MembershipProvider for Broken {
        fn sets_for(
            &self,
            _user: UserId,
        ) -> futures_core::future::BoxFuture<'_, Result<Vec<Uuid>, wrapt_identity::IdentityError>>
        {
            Box::pin(async { Err(wrapt_identity::IdentityError::ServiceUnavailable("members")) })
        }
    }
    let f = fixture_with(base_config(), vec![Arc::new(Broken)]).await;
    seeded(&f).await;
    assert!(
        f.identity
            .principal_for(TOM, PrincipalKind::Session)
            .await
            .is_err()
    );
}
