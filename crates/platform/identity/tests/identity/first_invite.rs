//! The first-invite state (OV5d, ADR-0125 section 7): `Identity::first_invite_pending`, the
//! durable `identity.instance.first_invite_at` and its migration backfill. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use support::{Fixture, MAYA, TOM, admin_cx, advance, cx_with, fixture, seeds};
use wrapt_core::principal::{PrincipalKind, Role};
use wrapt_core::time::{Clock as _, Timestamp};
use wrapt_core::{ErrorCode, HasErrorCode};
use wrapt_identity::{CreateInvites, CreateOutcomeKind, InviteDelivery};

async fn one_admin() -> Fixture {
    let f = fixture().await;
    f.identity.seed_users(&seeds()[..1]).await.unwrap();
    f.sink.take();
    f
}

async fn invite(f: &Fixture, email: &str) -> CreateOutcomeKind {
    f.identity
        .create_invites(
            &admin_cx(f, MAYA, 60),
            CreateInvites {
                emails: vec![email.to_owned()],
                role: Role::Member,
                delivery: InviteDelivery::Link,
            },
        )
        .await
        .unwrap()[0]
        .kind
}

async fn first_invite_at(f: &Fixture) -> Option<Timestamp> {
    sqlx::query_scalar("SELECT first_invite_at FROM identity.instance")
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn first_invite_pending_until_first_invite_or_second_member() {
    let f = one_admin().await;
    let cx = admin_cx(&f, MAYA, 60);
    assert!(f.identity.first_invite_pending(&cx).await.unwrap());
    assert!(first_invite_at(&f).await.is_none());

    // A refused invite (an address that is already a user) does not end it.
    assert_eq!(
        invite(&f, "maya@wrapt.example").await,
        CreateOutcomeKind::AlreadyAUser
    );
    assert!(f.identity.first_invite_pending(&cx).await.unwrap());

    // The first invite ends it, and the time is stored.
    assert_eq!(
        invite(&f, "lena@wrapt.example").await,
        CreateOutcomeKind::Invited
    );
    assert!(!f.identity.first_invite_pending(&cx).await.unwrap());
    let at = first_invite_at(&f).await.expect("first_invite_at is set");

    // A later invite does not move it.
    advance(&f, 60);
    assert_eq!(
        invite(&f, "omar@wrapt.example").await,
        CreateOutcomeKind::Invited
    );
    assert_eq!(first_invite_at(&f).await, Some(at));

    // A second active person ends it without any invite.
    let g = one_admin().await;
    assert!(
        g.identity
            .first_invite_pending(&admin_cx(&g, MAYA, 60))
            .await
            .unwrap()
    );
    g.identity.seed_users(&seeds()[1..2]).await.unwrap();
    assert!(
        !g.identity
            .first_invite_pending(&admin_cx(&g, MAYA, 60))
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn first_invite_pending_is_admin_only() {
    let f = one_admin().await;
    let member = cx_with(&f, TOM, Role::Member, PrincipalKind::Session, Some(60));
    let e = f.identity.first_invite_pending(&member).await.unwrap_err();
    assert_eq!(e.error_code(), ErrorCode::Forbidden);
}

#[tokio::test]
async fn first_invite_stays_done_after_the_invite_row_is_swept() {
    let f = one_admin().await;
    let cx = admin_cx(&f, MAYA, 60);
    assert_eq!(
        invite(&f, "lena@wrapt.example").await,
        CreateOutcomeKind::Invited
    );
    // Both invite rows go: 32 days later the expired invite is past the retention cutoff.
    advance(&f, 32 * 86_400);
    let now = f.clock.now();
    let cutoff = Timestamp::from_jiff(
        now.as_jiff()
            .checked_sub(jiff::SignedDuration::from_secs(30 * 86_400))
            .unwrap(),
    );
    assert_eq!(f.identity.privacy_expire_invites(cutoff).await.unwrap(), 1);
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM identity.invite")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(rows, 0);
    assert!(!f.identity.first_invite_pending(&cx).await.unwrap());
}

/// The migration's backfill, run again over the states it must tell apart.
const MIGRATION: &str = include_str!("../../migrations/20261202100000_first_invite_at.sql");

async fn rerun_backfill(f: &Fixture) -> Option<Timestamp> {
    sqlx::query("UPDATE identity.instance SET first_invite_at = NULL")
        .execute(f.test.admin())
        .await
        .unwrap();
    sqlx::raw_sql(MIGRATION)
        .execute(f.test.admin())
        .await
        .unwrap();
    first_invite_at(f).await
}

#[tokio::test]
async fn the_backfill_marks_instances_that_already_invited_or_have_two_members() {
    // One person, no invite: stays null.
    let f = one_admin().await;
    assert!(rerun_backfill(&f).await.is_none());
    // An invite row exists (even when the invite is later gone from the table, this is the
    // only evidence the migration has): set.
    assert_eq!(
        invite(&f, "lena@wrapt.example").await,
        CreateOutcomeKind::Invited
    );
    assert!(rerun_backfill(&f).await.is_some());
    // Two active people and no invite: set.
    let g = one_admin().await;
    g.identity.seed_users(&seeds()[1..2]).await.unwrap();
    assert!(rerun_backfill(&g).await.is_some());
    // Two people of whom the second is deactivated: stays null.
    let h = one_admin().await;
    h.identity.seed_users(&seeds()[1..2]).await.unwrap();
    sqlx::query("UPDATE identity.\"user\" SET status = 'deactivated' WHERE id = $1")
        .bind(TOM.as_uuid())
        .execute(h.test.admin())
        .await
        .unwrap();
    assert!(rerun_backfill(&h).await.is_none());
}
