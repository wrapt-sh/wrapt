//! Admin invites (ADR-0109 §2): create, list, resend, revoke, preview and redeem. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;

use sha2::{Digest as _, Sha256};
use support::{
    Fixture, MAYA, TOM, ZOE, admin_cx, advance, base_config, cx_with, fixture, fixture_with, seeds,
};
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::principal::{PrincipalKind, Role};
use wrapt_core::time::Clock as _;
use wrapt_core::{ErrorCode, HasErrorCode};
use wrapt_identity::{
    CreateInvites, CreateOutcome, CreateOutcomeKind, IdentityError, IdentityEvent, InviteDelivery,
    InviteQuery, InviteRefusal, InviteRevokeReason, InviteState, RedeemFailure, email_sha256_hex,
};

async fn seeded() -> Fixture {
    let f = fixture().await;
    f.identity.seed_users(&seeds()).await.unwrap();
    f.sink.take();
    f
}

fn request(emails: &[&str], role: Role) -> CreateInvites {
    CreateInvites {
        emails: emails.iter().map(|e| (*e).to_owned()).collect(),
        role,
        delivery: InviteDelivery::Link,
    }
}

async fn create(f: &Fixture, emails: &[&str], role: Role) -> Vec<CreateOutcome> {
    f.identity
        .create_invites(&admin_cx(f, MAYA, 60), request(emails, role))
        .await
        .unwrap()
}

fn kinds(out: &[CreateOutcome]) -> Vec<CreateOutcomeKind> {
    out.iter().map(|o| o.kind).collect()
}

fn query(state: Option<InviteState>, limit: u32) -> InviteQuery {
    InviteQuery {
        state,
        after: None,
        limit,
    }
}

#[tokio::test]
async fn create_shows_the_token_once_and_stores_only_its_hash() {
    let f = seeded().await;
    let out = create(&f, &["Lena.Brandt@Wrapt.Example"], Role::Member).await;
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].kind, CreateOutcomeKind::Invited);
    assert_eq!(out[0].email, "lena.brandt@wrapt.example");
    let issued = out[0].issued.as_ref().unwrap();
    assert!(issued.token.starts_with("hrn_inv_"));
    assert_eq!(issued.token.len(), 8 + 43);
    assert_eq!(
        issued.link,
        format!("http://localhost:5173/invite#{}", issued.token)
    );
    let invite = &issued.invite;
    assert_eq!(invite.state, InviteState::Pending);
    assert_eq!(invite.role, Role::Member);
    assert_eq!(invite.invited_by, MAYA);
    assert_eq!(invite.invited_by_name, "Maya Lind");
    assert_eq!(invite.delivery, InviteDelivery::Link);

    // Only the SHA-256 of the token is stored, and nothing else holds the token.
    let hash: Vec<u8> = sqlx::query_scalar("SELECT token_hash FROM identity.invite")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(hash, Sha256::digest(issued.token.as_bytes()).to_vec());
    let leaked: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM identity.invite i WHERE i::text LIKE '%' || $1 || '%'",
    )
    .bind(&issued.token)
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(leaked, 0);
    // The list and the sink never show it either.
    let page = f
        .identity
        .list_invites(&admin_cx(&f, MAYA, 60), query(None, 10))
        .await
        .unwrap();
    assert!(!format!("{page:?}").contains(&issued.token));
    let events = format!("{:?}", f.sink.events());
    assert!(!events.contains(&issued.token));
    assert!(!events.contains("lena.brandt"));
    assert_eq!(
        f.sink.events(),
        vec![IdentityEvent::InviteCreated {
            invite_id: invite.id,
            role: Role::Member,
            email_sha256: email_sha256_hex("lena.brandt@wrapt.example"),
            by: MAYA,
        }]
    );
}

#[tokio::test]
async fn an_invite_expires_24_hours_after_the_clock_by_default_and_by_configuration() {
    let f = seeded().await;
    let out = create(&f, &["a@wrapt.example"], Role::Member).await;
    let invite = out[0].issued.as_ref().unwrap().invite.clone();
    assert_eq!(
        invite.expires_at.as_jiff().as_second() - invite.created_at.as_jiff().as_second(),
        24 * 3600
    );
    assert_eq!(invite.created_at, f.clock.now());

    let mut config = base_config();
    config.invites.ttl_hours = 2;
    let g = fixture_with(config, vec![]).await;
    g.identity.seed_users(&seeds()).await.unwrap();
    let out = create(&g, &["a@wrapt.example"], Role::Member).await;
    let invite = &out[0].issued.as_ref().unwrap().invite;
    assert_eq!(
        invite.expires_at.as_jiff().as_second() - invite.created_at.as_jiff().as_second(),
        2 * 3600
    );
}

#[tokio::test]
async fn each_address_gets_its_outcome_in_order() {
    let f = seeded().await;
    let first = create(&f, &["pending@wrapt.example"], Role::Member).await;
    assert_eq!(first[0].kind, CreateOutcomeKind::Invited);
    let out = create(
        &f,
        &[
            "not an email",
            "x@other.example",
            "tom@wrapt.example",
            "Pending@Wrapt.Example",
            "fresh@wrapt.example",
        ],
        Role::Member,
    )
    .await;
    assert_eq!(
        kinds(&out),
        [
            CreateOutcomeKind::InvalidEmail,
            CreateOutcomeKind::InvalidDomain,
            CreateOutcomeKind::AlreadyAUser,
            CreateOutcomeKind::InvitePending,
            CreateOutcomeKind::Invited,
        ]
    );
    assert!(out.iter().take(4).all(|o| o.issued.is_none()));
    assert_eq!(out[3].email, "pending@wrapt.example");
}

#[tokio::test]
async fn a_guest_may_be_invited_from_any_domain_but_a_deactivated_user_still_counts() {
    let f = seeded().await;
    let out = create(&f, &["pal@elsewhere.example"], Role::Guest).await;
    assert_eq!(out[0].kind, CreateOutcomeKind::Invited);
    f.identity
        .set_status(
            &admin_cx(&f, MAYA, 60),
            TOM,
            wrapt_identity::UserStatus::Deactivated,
        )
        .await
        .unwrap();
    let out = create(&f, &["tom@wrapt.example"], Role::Member).await;
    assert_eq!(out[0].kind, CreateOutcomeKind::AlreadyAUser);
}

#[tokio::test]
async fn duplicates_in_one_request_repeat_the_first_outcome() {
    let f = seeded().await;
    let out = create(
        &f,
        &[
            "new@wrapt.example",
            "NEW@wrapt.example",
            "bad",
            "bad",
            "tom@wrapt.example",
            "tom@wrapt.example",
        ],
        Role::Member,
    )
    .await;
    assert_eq!(
        kinds(&out),
        [
            CreateOutcomeKind::Invited,
            CreateOutcomeKind::InvitePending,
            CreateOutcomeKind::InvalidEmail,
            CreateOutcomeKind::InvalidEmail,
            CreateOutcomeKind::AlreadyAUser,
            CreateOutcomeKind::AlreadyAUser,
        ]
    );
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM identity.invite")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(n, 1);
}

#[tokio::test]
async fn zero_and_more_than_fifty_emails_are_invalid() {
    let f = seeded().await;
    let cx = admin_cx(&f, MAYA, 60);
    let e = f
        .identity
        .create_invites(&cx, request(&[], Role::Member))
        .await
        .unwrap_err();
    assert_eq!(e.error_code(), ErrorCode::ValidationFailed);
    let many: Vec<String> = (0..51).map(|i| format!("p{i}@wrapt.example")).collect();
    let e = f
        .identity
        .create_invites(
            &cx,
            CreateInvites {
                emails: many.clone(),
                role: Role::Member,
                delivery: InviteDelivery::Link,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(e.error_code(), ErrorCode::ValidationFailed);
    let fifty = f
        .identity
        .create_invites(
            &cx,
            CreateInvites {
                emails: many[..50].to_vec(),
                role: Role::Member,
                delivery: InviteDelivery::Link,
            },
        )
        .await
        .unwrap();
    assert!(fifty.iter().all(|o| o.kind == CreateOutcomeKind::Invited));
}

#[tokio::test]
async fn an_expired_open_invite_is_closed_and_replaced() {
    let f = seeded().await;
    let old = create(&f, &["late@wrapt.example"], Role::Member).await[0]
        .issued
        .clone()
        .unwrap();
    advance(&f, 24 * 3600 + 1);
    f.sink.take();
    let out = create(&f, &["late@wrapt.example"], Role::Member).await;
    assert_eq!(out[0].kind, CreateOutcomeKind::Invited);
    let new = out[0].issued.as_ref().unwrap();
    assert_ne!(new.token, old.token);
    let cx = admin_cx(&f, MAYA, 60);
    let closed = f.identity.invite(&cx, old.invite.id).await.unwrap();
    assert_eq!(closed.state, InviteState::Revoked);
    assert_eq!(closed.revoke_reason, Some(InviteRevokeReason::Expired));
    assert_eq!(new.invite.state, InviteState::Pending);
    let events = f.sink.events();
    assert!(matches!(
        &events[0],
        IdentityEvent::InviteRevoked { invite_id, reason, .. }
            if *invite_id == old.invite.id && reason == "expired"
    ));
    assert!(matches!(&events[1], IdentityEvent::InviteCreated { .. }));
}

#[tokio::test]
async fn the_list_filters_by_state_and_pages_newest_first() {
    let f = seeded().await;
    let cx = admin_cx(&f, MAYA, 60);
    let mut ids = Vec::new();
    for name in ["a", "b", "c"] {
        let out = create(&f, &[&format!("{name}@wrapt.example")], Role::Member).await;
        ids.push(out[0].issued.as_ref().unwrap().invite.id);
        advance(&f, 60);
    }
    f.identity.revoke_invite(&cx, ids[0]).await.unwrap();
    advance(&f, 24 * 3600);
    let d = create(&f, &["d@wrapt.example"], Role::Member).await;
    let d_id = d[0].issued.as_ref().unwrap().invite.id;

    let state_of = |s| {
        let f = &f;
        let cx = admin_cx(f, MAYA, 60);
        async move {
            f.identity
                .list_invites(&cx, query(Some(s), 50))
                .await
                .unwrap()
                .invites
                .into_iter()
                .map(|i| i.id)
                .collect::<Vec<_>>()
        }
    };
    assert_eq!(state_of(InviteState::Pending).await, [d_id]);
    assert_eq!(state_of(InviteState::Expired).await, [ids[2], ids[1]]);
    assert_eq!(state_of(InviteState::Revoked).await, [ids[0]]);
    assert!(state_of(InviteState::Redeemed).await.is_empty());

    let first = f.identity.list_invites(&cx, query(None, 3)).await.unwrap();
    assert_eq!(
        first.invites.iter().map(|i| i.id).collect::<Vec<_>>(),
        [d_id, ids[2], ids[1]]
    );
    let next = first.next.expect("one more");
    let rest = f
        .identity
        .list_invites(
            &cx,
            InviteQuery {
                state: None,
                after: Some(next),
                limit: 3,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        rest.invites.iter().map(|i| i.id).collect::<Vec<_>>(),
        [ids[0]]
    );
    assert!(rest.next.is_none());
    for bad in [0, 101] {
        let e = f
            .identity
            .list_invites(&cx, query(None, bad))
            .await
            .unwrap_err();
        assert_eq!(e.error_code(), ErrorCode::ValidationFailed);
    }
}

#[tokio::test]
async fn resend_makes_a_new_row_and_closes_the_old_one_in_one_transaction() {
    let f = seeded().await;
    let cx = admin_cx(&f, MAYA, 60);
    let old = create(&f, &["r@wrapt.example"], Role::Member).await[0]
        .issued
        .clone()
        .unwrap();
    f.sink.take();
    advance(&f, 3600);
    let new = f
        .identity
        .resend_invite(&cx, old.invite.id, InviteDelivery::Email)
        .await
        .unwrap();
    assert_ne!(new.token, old.token);
    assert_eq!(new.invite.resent_from, Some(old.invite.id));
    assert_eq!(new.invite.delivery, InviteDelivery::Email);
    assert_eq!(new.invite.state, InviteState::Pending);
    assert!(new.invite.expires_at > old.invite.expires_at);
    let closed = f.identity.invite(&cx, old.invite.id).await.unwrap();
    assert_eq!(closed.state, InviteState::Revoked);
    assert_eq!(closed.revoke_reason, Some(InviteRevokeReason::Resent));
    assert!(matches!(
        f.sink.events().as_slice(),
        [IdentityEvent::InviteResent { invite_id, resent_from, .. }]
            if *invite_id == new.invite.id && *resent_from == old.invite.id
    ));
    // The old link is revoked; the new one previews as pending.
    let preview = f
        .identity
        .preview_invite(&old.token)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(preview.state, InviteState::Revoked);
    let preview = f
        .identity
        .preview_invite(&new.token)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(preview.state, InviteState::Pending);

    // A revoked invite cannot be resent; an expired one can.
    let e = f
        .identity
        .resend_invite(&cx, old.invite.id, InviteDelivery::Link)
        .await
        .unwrap_err();
    assert_eq!(e.error_code(), ErrorCode::Conflict);
    advance(&f, 25 * 3600);
    let again = f
        .identity
        .resend_invite(&cx, new.invite.id, InviteDelivery::Link)
        .await
        .unwrap();
    assert_eq!(again.invite.state, InviteState::Pending);
    let e = f
        .identity
        .resend_invite(&cx, Uuid::now_v7(), InviteDelivery::Link)
        .await
        .unwrap_err();
    assert_eq!(e.error_code(), ErrorCode::NotFound);
}

#[tokio::test]
async fn a_failed_event_rolls_the_resend_back() {
    let f = seeded().await;
    let cx = admin_cx(&f, MAYA, 60);
    let old = create(&f, &["r@wrapt.example"], Role::Member).await[0]
        .issued
        .clone()
        .unwrap();
    let failing = support::with_sink(&f, f.test.db(), Arc::new(support::FailingSink));
    let e = failing
        .resend_invite(&cx, old.invite.id, InviteDelivery::Link)
        .await
        .unwrap_err();
    assert!(matches!(e, IdentityError::Internal(_)));
    let still = f.identity.invite(&cx, old.invite.id).await.unwrap();
    assert_eq!(still.state, InviteState::Pending);
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM identity.invite")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(n, 1);
}

#[tokio::test]
async fn revoke_closes_an_unredeemed_invite_and_refuses_the_rest() {
    let f = seeded().await;
    let cx = admin_cx(&f, MAYA, 60);
    let issued = create(&f, &["v@wrapt.example"], Role::Member).await[0]
        .issued
        .clone()
        .unwrap();
    f.sink.take();
    let revoked = f
        .identity
        .revoke_invite(&cx, issued.invite.id)
        .await
        .unwrap();
    assert_eq!(revoked.state, InviteState::Revoked);
    assert_eq!(revoked.revoke_reason, Some(InviteRevokeReason::Revoked));
    assert!(revoked.revoked_at.is_some());
    assert!(matches!(
        f.sink.events().as_slice(),
        [IdentityEvent::InviteRevoked { reason, by, .. }] if reason == "revoked" && *by == MAYA
    ));
    // Already revoked.
    let e = f
        .identity
        .revoke_invite(&cx, issued.invite.id)
        .await
        .unwrap_err();
    assert_eq!(e.error_code(), ErrorCode::Conflict);
    // A new invite for the address is allowed once the old one is closed.
    let out = create(&f, &["v@wrapt.example"], Role::Member).await;
    assert_eq!(out[0].kind, CreateOutcomeKind::Invited);
    // Redeemed.
    let token = out[0].issued.as_ref().unwrap().token.clone();
    f.identity.redeem_invite(&token, TOM).await.unwrap();
    let id = out[0].issued.as_ref().unwrap().invite.id;
    let e = f.identity.revoke_invite(&cx, id).await.unwrap_err();
    assert_eq!(e.error_code(), ErrorCode::Conflict);
}

#[tokio::test]
async fn only_admins_manage_invites_and_an_admin_invite_needs_step_up() {
    let f = seeded().await;
    let member = cx_with(&f, TOM, Role::Member, PrincipalKind::Session, Some(60));
    let e = f
        .identity
        .create_invites(&member, request(&["x@wrapt.example"], Role::Member))
        .await
        .unwrap_err();
    assert_eq!(e.error_code(), ErrorCode::Forbidden);
    let e = f
        .identity
        .list_invites(&member, query(None, 10))
        .await
        .unwrap_err();
    assert_eq!(e.error_code(), ErrorCode::Forbidden);
    let id = create(&f, &["x@wrapt.example"], Role::Member).await[0]
        .issued
        .as_ref()
        .unwrap()
        .invite
        .id;
    let e = f
        .identity
        .resend_invite(&member, id, InviteDelivery::Link)
        .await
        .unwrap_err();
    assert_eq!(e.error_code(), ErrorCode::Forbidden);
    let e = f.identity.revoke_invite(&member, id).await.unwrap_err();
    assert_eq!(e.error_code(), ErrorCode::Forbidden);

    // A stale sign-in may invite members but not admins.
    let stale = admin_cx(&f, MAYA, 3600);
    let ok = f
        .identity
        .create_invites(&stale, request(&["m@wrapt.example"], Role::Member))
        .await
        .unwrap();
    assert_eq!(ok[0].kind, CreateOutcomeKind::Invited);
    let e = f
        .identity
        .create_invites(&stale, request(&["boss@wrapt.example"], Role::Admin))
        .await
        .unwrap_err();
    assert_eq!(e.error_code(), ErrorCode::StepUpRequired);
    // A fresh one may; and resending an admin invite needs step-up too.
    let fresh = admin_cx(&f, MAYA, 60);
    let admin_invite = f
        .identity
        .create_invites(&fresh, request(&["boss@wrapt.example"], Role::Admin))
        .await
        .unwrap()[0]
        .issued
        .clone()
        .unwrap();
    let e = f
        .identity
        .resend_invite(&stale, admin_invite.invite.id, InviteDelivery::Link)
        .await
        .unwrap_err();
    assert_eq!(e.error_code(), ErrorCode::StepUpRequired);
    f.identity
        .resend_invite(&fresh, admin_invite.invite.id, InviteDelivery::Link)
        .await
        .unwrap();
}

#[tokio::test]
async fn preview_reports_each_state_and_nothing_for_unknown_tokens() {
    let f = seeded().await;
    let cx = admin_cx(&f, MAYA, 60);
    let a = create(&f, &["a@wrapt.example"], Role::Member).await[0]
        .issued
        .clone()
        .unwrap();
    let p = f.identity.preview_invite(&a.token).await.unwrap().unwrap();
    assert_eq!(
        (
            p.state,
            p.email.as_str(),
            p.role,
            p.invited_by_name.as_str()
        ),
        (
            InviteState::Pending,
            "a@wrapt.example",
            Role::Member,
            "Maya Lind"
        )
    );
    assert_eq!(p.expires_at, a.invite.expires_at);
    advance(&f, 24 * 3600);
    assert_eq!(
        f.identity
            .preview_invite(&a.token)
            .await
            .unwrap()
            .unwrap()
            .state,
        InviteState::Expired
    );
    f.identity.revoke_invite(&cx, a.invite.id).await.unwrap();
    assert_eq!(
        f.identity
            .preview_invite(&a.token)
            .await
            .unwrap()
            .unwrap()
            .state,
        InviteState::Revoked
    );
    let b = create(&f, &["b@wrapt.example"], Role::Member).await[0]
        .issued
        .clone()
        .unwrap();
    f.identity.redeem_invite(&b.token, TOM).await.unwrap();
    let p = f.identity.preview_invite(&b.token).await.unwrap().unwrap();
    assert_eq!(p.state, InviteState::Redeemed);
    assert_eq!(p.redeemed_user, Some(TOM));
    // Unknown and malformed tokens are alike.
    let unknown = format!("hrn_inv_{}", "A".repeat(43));
    assert!(f.identity.preview_invite(&unknown).await.unwrap().is_none());
    assert!(
        f.identity
            .preview_invite("nonsense")
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        f.identity
            .preview_invite(&b.token[..20])
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn redeeming_checks_used_revoked_and_expired_and_records_an_event() {
    let f = seeded().await;
    let cx = admin_cx(&f, MAYA, 60);
    let a = create(&f, &["a@wrapt.example"], Role::Member).await[0]
        .issued
        .clone()
        .unwrap();
    f.sink.take();
    let got = f.identity.redeem_invite(&a.token, TOM).await.unwrap();
    assert_eq!(got.state, InviteState::Redeemed);
    assert_eq!(got.redeemed_user, Some(TOM));
    assert!(matches!(
        f.sink.events().as_slice(),
        [IdentityEvent::InviteRedeemed { invite_id, user_id, invited_by, .. }]
            if *invite_id == a.invite.id && *user_id == TOM && *invited_by == MAYA
    ));
    let used = f.identity.redeem_invite(&a.token, ZOE).await.unwrap_err();
    assert!(matches!(used, RedeemFailure::Refused(InviteRefusal::Used)));

    let b = create(&f, &["b@wrapt.example"], Role::Member).await[0]
        .issued
        .clone()
        .unwrap();
    f.identity.revoke_invite(&cx, b.invite.id).await.unwrap();
    let e = f.identity.redeem_invite(&b.token, ZOE).await.unwrap_err();
    assert!(matches!(e, RedeemFailure::Refused(InviteRefusal::Revoked)));

    let c = create(&f, &["c@wrapt.example"], Role::Member).await[0]
        .issued
        .clone()
        .unwrap();
    advance(&f, 24 * 3600);
    let e = f.identity.redeem_invite(&c.token, ZOE).await.unwrap_err();
    assert!(matches!(e, RedeemFailure::Refused(InviteRefusal::Expired)));

    let e = f
        .identity
        .redeem_invite(&format!("hrn_inv_{}", "B".repeat(43)), ZOE)
        .await
        .unwrap_err();
    assert!(matches!(e, RedeemFailure::Refused(InviteRefusal::Unknown)));
}

#[tokio::test]
async fn two_concurrent_redemptions_have_exactly_one_winner() {
    let f = seeded().await;
    let a = create(&f, &["race@wrapt.example"], Role::Member).await[0]
        .issued
        .clone()
        .unwrap();
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let mut tasks = Vec::new();
    for user in [TOM, ZOE] {
        let identity = f.identity.clone();
        let token = a.token.clone();
        let barrier = barrier.clone();
        tasks.push(tokio::spawn(async move {
            barrier.wait().await;
            identity.redeem_invite(&token, user).await
        }));
    }
    let mut wins = 0;
    let mut used = 0;
    let mut winners: Vec<UserId> = Vec::new();
    for t in tasks {
        match t.await.unwrap() {
            Ok(invite) => {
                wins += 1;
                winners.extend(invite.redeemed_user);
            }
            Err(RedeemFailure::Refused(InviteRefusal::Used)) => used += 1,
            Err(other) => panic!("unexpected {other:?}"),
        }
    }
    assert_eq!((wins, used), (1, 1));
    let events = f
        .sink
        .events()
        .into_iter()
        .filter(|e| matches!(e, IdentityEvent::InviteRedeemed { .. }))
        .count();
    assert_eq!(events, 1);
    let stored: Option<Uuid> =
        sqlx::query_scalar("SELECT redeemed_user_id FROM identity.invite WHERE id = $1")
            .bind(a.invite.id)
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(stored, winners.first().map(UserId::as_uuid));
}

#[tokio::test]
async fn the_invite_ttl_defaults_to_24_hours_and_is_validated() {
    assert_eq!(base_config().invites.ttl_hours, 24);
    let parsed: wrapt_identity::IdentityConfig =
        toml::from_str("public_origin = \"http://localhost:5173\"\n[invites]\nttl_hours = 48\n")
            .unwrap();
    assert_eq!(parsed.invites.ttl_hours, 48);
    for bad in [0, 721] {
        let mut config = base_config();
        config.invites.ttl_hours = bad;
        let e = wrapt_identity::Identity::new(
            wrapt_identity::IdentityDeps {
                db: wrapt_db::Db::from_pool(
                    sqlx::postgres::PgPoolOptions::new()
                        .connect_lazy("postgres://nobody@127.0.0.1:1/none")
                        .unwrap(),
                    std::time::Duration::from_secs(1),
                ),
                clock: std::sync::Arc::new(wrapt_core::time::SystemClock),
                sink: std::sync::Arc::new(wrapt_identity::TracingSink),
                membership: vec![],
            },
            config,
            &support::dev_env(),
        )
        .unwrap_err();
        assert!(matches!(e, IdentityError::Config(_)), "{bad}");
    }
}

#[tokio::test]
async fn an_empty_workspace_domain_list_allows_member_and_admin_invites_from_any_address() {
    let mut config = base_config();
    config.workspace_domains = Vec::new();
    let f = fixture_with(config, vec![]).await;
    f.identity.seed_users(&seeds()).await.unwrap();
    let out = create(&f, &["ada@elsewhere.example"], Role::Member).await;
    assert_eq!(kinds(&out), [CreateOutcomeKind::Invited]);
    let out = create(&f, &["lead@other.example"], Role::Admin).await;
    assert_eq!(kinds(&out), [CreateOutcomeKind::Invited]);
}

#[tokio::test]
async fn a_non_empty_workspace_domain_list_still_refuses_outside_it_for_member_and_admin() {
    // The company case: today's behaviour, pinned.
    let f = seeded().await;
    for role in [Role::Member, Role::Admin] {
        let out = create(&f, &["x@elsewhere.example"], role).await;
        assert_eq!(kinds(&out), [CreateOutcomeKind::InvalidDomain], "{role:?}");
    }
    let out = create(&f, &["ok@wrapt.example"], Role::Member).await;
    assert_eq!(kinds(&out), [CreateOutcomeKind::Invited]);
}
