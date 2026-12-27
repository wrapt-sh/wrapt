//! The sign-in check of a move (OV4f plan D7): who is locked out at the new address,
//! computed over the target's post-restore effective state. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use support::fake_issuer::CLIENT_ID;
use support::generic::{Multi, multi_with};
use support::password::{PASSWORD, store_password};
use support::{MAYA, TOM, ZOE};
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::principal::{PrincipalKind, Role};
use wrapt_core::time::Clock as _;
use wrapt_identity::move_check::{
    MoveMethod, MoveSignInCheck, MoveTarget, MoveTargetProvider, MoveWayIn,
};
use wrapt_identity::{IdentityError, UserStatus};

/// A different host than the source's `localhost`.
const NEW_HOST: &str = "https://new.wrapt.example";
/// Another port on the source's host: the same relying-party id.
const SAME_HOST: &str = "http://localhost:5174";

fn target(origin: &str) -> MoveTarget {
    MoveTarget {
        origin: origin.to_owned(),
        password: false,
        passkey: true,
        magic_link: false,
        file_providers: vec![],
    }
}

fn way(check: &MoveSignInCheck, user: UserId) -> MoveWayIn {
    check
        .people
        .iter()
        .find(|p| p.user_id == user)
        .unwrap_or_else(|| panic!("{user} is not in the check"))
        .way_in
        .clone()
}

async fn run(m: &Multi, t: &MoveTarget, tested: &[Uuid]) -> MoveSignInCheck {
    m.f.identity
        .move_sign_in_check(&m.admin(), t, tested)
        .await
        .unwrap()
}

async fn add_passkey(m: &Multi, user: UserId) {
    sqlx::query(
        "INSERT INTO identity.passkey (id, user_id, name, credential_id, credential, created_at)
         VALUES ($1, $2, 'laptop', $3, '{}', now())",
    )
    .bind(Uuid::now_v7())
    .bind(user.as_uuid())
    .bind(user.as_uuid().as_bytes().to_vec())
    .execute(m.f.test.admin())
    .await
    .unwrap();
}

async fn passkeys_on(m: &Multi) {
    support::passkey::enable_method(&m.f).await;
}

fn passkey_source(c: &mut wrapt_identity::IdentityConfig) {
    c.passkey.enabled = true;
}

#[tokio::test]
async fn password_on_gives_everyone_without_a_working_method_a_one_time_link() {
    let m = multi_with(false, |c| c.password.enabled = true).await;
    store_password(&m.f, MAYA, PASSWORD).await;
    let mut t = target(NEW_HOST);
    t.password = true;
    let check = run(&m, &t, &[]).await;
    assert!(check.password_on_after_move);
    assert_eq!(
        way(&check, MAYA),
        MoveWayIn::KeepsWorking(MoveMethod::Password)
    );
    assert_eq!(way(&check, TOM), MoveWayIn::OneTimeLink);
    assert_eq!(way(&check, ZOE), MoveWayIn::OneTimeLink);
    assert!(!check.blocks());
    let mut links = check.link_users();
    links.sort_by_key(UserId::as_uuid);
    assert_eq!(links, [TOM, ZOE]);
}

#[tokio::test]
async fn passkey_only_people_are_blocked_on_a_new_host_and_keep_working_on_the_same_host() {
    let m = multi_with(false, passkey_source).await;
    passkeys_on(&m).await;
    add_passkey(&m, MAYA).await;
    add_passkey(&m, TOM).await;

    let moved = run(&m, &target(NEW_HOST), &[]).await;
    assert_eq!(way(&moved, TOM), MoveWayIn::Blocked);
    assert_eq!(way(&moved, MAYA), MoveWayIn::Blocked);
    assert!(moved.blocks(), "a blocked person refuses the move");
    assert!(!moved.admin_has_way_in);
    let blocked: Vec<_> = moved.blocked().iter().map(|p| p.user_id).collect();
    assert!(blocked.contains(&TOM) && blocked.contains(&MAYA));

    let same = run(&m, &target(SAME_HOST), &[]).await;
    assert_eq!(
        way(&same, TOM),
        MoveWayIn::KeepsWorking(MoveMethod::Passkey)
    );
    assert_eq!(
        way(&same, MAYA),
        MoveWayIn::KeepsWorking(MoveMethod::Passkey)
    );
    // Zoe has nothing at all: still blocked.
    assert_eq!(way(&same, ZOE), MoveWayIn::Blocked);
    // A target that has passkeys off does not keep them working.
    let mut off = target(SAME_HOST);
    off.passkey = false;
    assert_eq!(way(&run(&m, &off, &[]).await, TOM), MoveWayIn::Blocked);
    // The email link never counts.
    let mut magic = target(NEW_HOST);
    magic.magic_link = true;
    assert_eq!(way(&run(&m, &magic, &[]).await, ZOE), MoveWayIn::Blocked);
}

#[tokio::test]
async fn deactivating_the_blocked_person_unblocks_the_move() {
    let m = multi_with(false, passkey_source).await;
    passkeys_on(&m).await;
    add_passkey(&m, MAYA).await;
    add_passkey(&m, ZOE).await;
    let t = target(SAME_HOST);
    let before = run(&m, &t, &[]).await;
    assert_eq!(way(&before, TOM), MoveWayIn::Blocked);
    assert!(before.blocks());

    m.f.identity
        .set_status(&m.admin(), TOM, UserStatus::Deactivated)
        .await
        .unwrap();
    let after = run(&m, &t, &[]).await;
    assert!(after.people.iter().all(|p| p.user_id != TOM));
    assert!(!after.blocks());
    assert!(after.admin_has_way_in);
}

#[tokio::test]
async fn deactivation_refuses_the_last_admin_and_needs_a_recent_sign_in() {
    let m = multi_with(false, passkey_source).await;
    m.f.identity
        .set_status(&m.admin(), ZOE, UserStatus::Deactivated)
        .await
        .unwrap();
    let last =
        m.f.identity
            .set_status(&m.admin(), MAYA, UserStatus::Deactivated)
            .await;
    assert!(matches!(last, Err(IdentityError::Conflict(_))), "{last:?}");
    let stale = support::cx_with(&m.f, MAYA, Role::Admin, PrincipalKind::Session, Some(7200));
    assert!(
        m.f.identity
            .set_status(&stale, TOM, UserStatus::Deactivated)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn the_check_is_for_admins_only() {
    let m = multi_with(false, |_| {}).await;
    let member = support::member_cx(&m.f, TOM);
    let r =
        m.f.identity
            .move_sign_in_check(&member, &target(NEW_HOST), &[])
            .await;
    assert!(matches!(r, Err(IdentityError::NotFound)), "{r:?}");
}

#[tokio::test]
async fn no_admin_with_a_way_in_refuses_the_move_even_when_a_member_has_one() {
    let m = multi_with(false, passkey_source).await;
    passkeys_on(&m).await;
    add_passkey(&m, TOM).await;
    let check = run(&m, &target(SAME_HOST), &[]).await;
    assert_eq!(
        way(&check, TOM),
        MoveWayIn::KeepsWorking(MoveMethod::Passkey)
    );
    assert!(!check.admin_has_way_in);
    assert!(check.blocks());
}

/// Links `user` to the provider `provider` with a subject, the way a first sign-in does.
async fn link(m: &Multi, user: UserId, provider: Uuid) {
    sqlx::query(
        "INSERT INTO identity.user_identity (provider_id, subject, user_id, created_at, last_login_at)
         VALUES ($1, $2, $3, now(), now())",
    )
    .bind(provider)
    .bind(format!("subject-{user}"))
    .bind(user.as_uuid())
    .execute(m.f.test.admin())
    .await
    .unwrap();
}

#[tokio::test]
async fn a_database_provider_keeps_a_person_working_only_when_tested_at_the_new_address() {
    let m = multi_with(false, |_| {}).await;
    let acme = m.provider("acme", &m.a, true).await;
    link(&m, TOM, acme).await;
    link(&m, MAYA, acme).await;
    let t = target(NEW_HOST);
    let untested = run(&m, &t, &[]).await;
    assert_eq!(way(&untested, TOM), MoveWayIn::Blocked);
    let p = untested.providers.iter().find(|p| p.id == acme).unwrap();
    assert!(p.testable && !p.tested && !p.file_configured);

    let tested = run(&m, &t, &[acme]).await;
    assert_eq!(
        way(&tested, TOM),
        MoveWayIn::KeepsWorking(MoveMethod::Provider("acme".to_owned()))
    );
    assert!(
        tested
            .providers
            .iter()
            .find(|p| p.id == acme)
            .unwrap()
            .tested
    );
    assert!(tested.admin_has_way_in);
    // Zoe has no identity: blocked, so the move is still refused until she is resolved.
    assert_eq!(way(&tested, ZOE), MoveWayIn::Blocked);
    assert!(tested.blocks());
}

#[tokio::test]
async fn a_disabled_database_provider_does_not_count_even_when_tested() {
    let m = multi_with(false, |_| {}).await;
    let acme = m.provider("acme", &m.a, true).await;
    link(&m, TOM, acme).await;
    // Straight in the table: the service refuses to switch off the last way in.
    set_enabled(&m, acme, false).await;
    let check = run(&m, &target(NEW_HOST), &[acme]).await;
    assert_eq!(way(&check, TOM), MoveWayIn::Blocked);
    assert!(
        !check
            .providers
            .iter()
            .find(|p| p.id == acme)
            .unwrap()
            .testable
    );
}

async fn set_enabled(m: &Multi, id: Uuid, enabled: bool) {
    sqlx::query("UPDATE identity.auth_provider SET enabled = $2 WHERE id = $1")
        .bind(id)
        .bind(enabled)
        .execute(m.f.test.admin())
        .await
        .unwrap();
}

fn google_of_target(m: &Multi) -> MoveTargetProvider {
    MoveTargetProvider {
        kind: "google".to_owned(),
        slug: "google".to_owned(),
        issuer: m.a.issuer(),
        client_id: CLIENT_ID.to_owned(),
    }
}

async fn google_row(m: &Multi) -> Uuid {
    let list = m.f.identity.list_auth_providers(&m.admin()).await.unwrap();
    list.iter()
        .find(|p| p.slug == "google")
        .unwrap()
        .id
        .unwrap()
}

#[tokio::test]
async fn a_source_file_provider_counts_only_when_the_target_reports_the_same_issuer_and_client() {
    let m = multi_with(true, |_| {}).await;
    let google = google_row(&m).await;
    sqlx::query("UPDATE identity.\"user\" SET google_sub = 'g-tom' WHERE id = $1")
        .bind(TOM.as_uuid())
        .execute(m.f.test.admin())
        .await
        .unwrap();

    // The target reports no Google: the source's file configuration does not move.
    let none = run(&m, &target(NEW_HOST), &[google]).await;
    assert_eq!(way(&none, TOM), MoveWayIn::Blocked);
    assert!(
        !none
            .providers
            .iter()
            .find(|p| p.id == google)
            .unwrap()
            .testable
    );

    // Another client id on the target: not the same provider.
    let mut other = target(NEW_HOST);
    let mut g = google_of_target(&m);
    g.client_id = "another-client.example".to_owned();
    other.file_providers = vec![g];
    assert_eq!(
        way(&run(&m, &other, &[google]).await, TOM),
        MoveWayIn::Blocked
    );

    // The same issuer (a trailing slash does not matter) and client id: it counts once tested.
    let mut same = target(NEW_HOST);
    let mut g = google_of_target(&m);
    g.issuer.push('/');
    same.file_providers = vec![g];
    assert_eq!(way(&run(&m, &same, &[]).await, TOM), MoveWayIn::Blocked);
    assert_eq!(
        way(&run(&m, &same, &[google]).await, TOM),
        MoveWayIn::KeepsWorking(MoveMethod::Google)
    );
}

#[tokio::test]
async fn a_password_row_with_a_null_enabled_follows_the_target_configuration() {
    let m = multi_with(false, |c| c.password.enabled = true).await;
    store_password(&m.f, MAYA, PASSWORD).await;
    // The row exists after the registry was listed: enabled is NULL (it follows the file).
    let null: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM identity.auth_provider WHERE kind = 'password' AND enabled IS NULL",
    )
    .fetch_one(m.f.test.admin())
    .await
    .unwrap();
    assert_eq!(null, 0, "no row before the check lists the registry");
    let mut off = target(NEW_HOST);
    off.password = false;
    let check = run(&m, &off, &[]).await;
    let null: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM identity.auth_provider WHERE kind = 'password' AND enabled IS NULL",
    )
    .fetch_one(m.f.test.admin())
    .await
    .unwrap();
    assert_eq!(null, 1);
    assert!(
        !check.password_on_after_move,
        "on at the source, off at the target"
    );
    assert_eq!(way(&check, MAYA), MoveWayIn::Blocked);
    assert_eq!(way(&check, TOM), MoveWayIn::Blocked);
    assert!(check.blocks());

    // An explicit choice moves with the database: off at the source, on at the target stays off.
    let m = multi_with(false, |c| c.password.enabled = true).await;
    let pw =
        m.f.identity
            .list_auth_providers(&m.admin())
            .await
            .unwrap()
            .into_iter()
            .find(|p| p.slug == "password")
            .unwrap();
    set_enabled(&m, pw.id.unwrap(), false).await;
    let mut on = target(NEW_HOST);
    on.password = true;
    assert!(!run(&m, &on, &[]).await.password_on_after_move);
}

#[tokio::test]
async fn the_provider_secret_probe_reads_one_row_with_the_configured_key() {
    use wrapt_core::KeyProbe;
    // No secret yet: empty.
    let m = multi_with(false, |_| {}).await;
    assert_eq!(
        m.f.identity.probe_provider_secret().await.unwrap(),
        KeyProbe::Empty
    );
    // A provider with a secret written by this module: the key opens it.
    m.provider("acme", &m.a, true).await;
    assert_eq!(
        m.f.identity.probe_provider_secret().await.unwrap(),
        KeyProbe::Ok
    );
    // The same database seen by an instance with another key, or none: failed, naming the store.
    let wrong = support::another(&m.f, {
        let mut c = support::base_config();
        c.provider_secret_key = Some(wrapt_config::Secret::new(base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            [9_u8; 32],
        )));
        c
    })
    .0;
    match wrong.probe_provider_secret().await.unwrap() {
        KeyProbe::Failed(reason) => assert!(reason.contains("identity.auth_provider_secret")),
        other => panic!("{other:?}"),
    }
    let none = support::another(&m.f, support::base_config()).0;
    match none.probe_provider_secret().await.unwrap() {
        KeyProbe::Failed(reason) => assert!(reason.contains("no key is configured"), "{reason}"),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn people_seen_since_counts_people_with_a_live_session() {
    let m = multi_with(false, |_| {}).await;
    let now = m.f.clock.now();
    assert_eq!(
        m.f.identity
            .people_seen_since(&m.admin(), now)
            .await
            .unwrap(),
        0
    );
    support::sign_in(&m.f, TOM).await;
    support::sign_in(&m.f, TOM).await;
    support::sign_in(&m.f, MAYA).await;
    // Two people, however many sessions.
    assert_eq!(
        m.f.identity
            .people_seen_since(&m.admin(), now)
            .await
            .unwrap(),
        2
    );
    // Nobody was seen after a later moment.
    support::advance(&m.f, 3600);
    let later = m.f.clock.now();
    assert_eq!(
        m.f.identity
            .people_seen_since(&m.admin(), later)
            .await
            .unwrap(),
        0
    );
    // Admin only.
    let member = support::member_cx(&m.f, TOM);
    assert!(matches!(
        m.f.identity.people_seen_since(&member, now).await,
        Err(IdentityError::NotFound)
    ));
}
