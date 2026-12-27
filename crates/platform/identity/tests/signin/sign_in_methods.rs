//! A person's sign-in methods (OS6g-2, ADR-0120 sections 3 and 5): the list (password, linked
//! identities with provider names, linkable providers), unlinking under step-up with the
//! last-usable-method guard and a per-person lock, Google through the synthetic id `google`, the
//! `user_identity.id` backfill, `provider_name` on the session list, and the instance-level
//! last-way-in guard on provider disable. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use sqlx::{query, query_scalar};
use std::sync::Arc;

use support::generic::{Multi, keyed, multi, multi_with, sign_in};
use support::magic::{Fake, enable};
use support::password::{PASSWORD, store_password};
use support::{cx_with, member_cx};
use uuid::Uuid;
use wrapt_authz::AuthzError;
use wrapt_core::id::UserId;
use wrapt_core::principal::{PrincipalKind, Role};
use wrapt_identity::{IdentityError, IdentityEvent, Preset};

const ADA: &str = "ada@wrapt.example";

fn conflict(r: &Result<impl std::fmt::Debug, IdentityError>, reason: &str) -> bool {
    matches!(r, Err(IdentityError::Conflict(r)) if *r == reason)
}

/// Links `user` to the provider `provider` with `subject`, the way a first sign-in does.
async fn link(m: &Multi, user: UserId, provider: Uuid, subject: &str) {
    query(
        "INSERT INTO identity.user_identity (provider_id, subject, user_id, created_at, last_login_at)
         VALUES ($1, $2, $3, now(), now())",
    )
    .bind(provider)
    .bind(subject)
    .bind(user.as_uuid())
    .execute(m.f.test.admin())
    .await
    .unwrap();
}

async fn identity_rows(m: &Multi, user: UserId) -> i64 {
    query_scalar("SELECT count(*) FROM identity.user_identity WHERE user_id = $1")
        .bind(user.as_uuid())
        .fetch_one(m.f.test.admin())
        .await
        .unwrap()
}

async fn set_google_sub(m: &Multi, user: UserId, sub: Option<&str>) {
    query("UPDATE identity.\"user\" SET google_sub = $2 WHERE id = $1")
        .bind(user.as_uuid())
        .bind(sub)
        .execute(m.f.test.admin())
        .await
        .unwrap();
}

fn member(m: &Multi, user: UserId, age: i64) -> wrapt_core::Ctx {
    cx_with(&m.f, user, Role::Member, PrincipalKind::Session, Some(age))
}

// (a)
#[tokio::test]
async fn the_list_has_the_password_status_the_persons_identities_and_the_linkable_providers() {
    let m = multi(false).await;
    let acme = m.provider("acme", &m.a, true).await;
    let beta = m.provider("beta", &m.b, true).await;
    let ada = m.member(ADA, Role::Member).await;
    link(&m, ada, acme, "ada-at-acme").await;
    link(&m, support::TOM, beta, "tom-at-beta").await;

    let view =
        m.f.identity
            .sign_in_methods()
            .list(&member(&m, ada, 60))
            .await
            .unwrap();
    assert!(!view.password.set && !view.password.enabled);
    assert!(view.password.changed_at.is_none());
    assert_eq!(view.identities.len(), 1, "{view:?}");
    let row = &view.identities[0];
    assert_eq!(row.provider_name, "Acme acme", "names, never ids");
    assert!(
        Uuid::parse_str(&row.id).is_ok(),
        "a generic row is addressed by a uuid"
    );
    assert!(row.preset.is_none() && row.last_login_at.is_some());
    let slugs: Vec<&str> = view.linkable.iter().map(|l| l.slug.as_str()).collect();
    assert_eq!(slugs, ["beta"], "only enabled providers not yet linked");
    assert_eq!(view.linkable[0].display_name, "Acme beta");

    // Nothing of another person: Tom sees his own link and nothing of Ada's.
    let tom =
        m.f.identity
            .sign_in_methods()
            .list(&member(&m, support::TOM, 60))
            .await
            .unwrap();
    assert_eq!(tom.identities.len(), 1);
    assert_eq!(tom.identities[0].provider_name, "Acme beta");
    assert_eq!(
        tom.linkable
            .iter()
            .map(|l| l.slug.as_str())
            .collect::<Vec<_>>(),
        ["acme"]
    );
}

#[tokio::test]
async fn a_disabled_provider_is_not_linkable_and_a_set_password_is_reported() {
    let m = multi_with(false, |c| c.password.enabled = true).await;
    m.provider("acme", &m.a, true).await;
    let beta = m.provider("beta", &m.b, true).await;
    let ada = m.member(ADA, Role::Member).await;
    store_password(&m.f, ada, PASSWORD).await;
    m.f.identity
        .set_auth_provider_enabled(&m.admin(), beta, false, None)
        .await
        .unwrap();
    let view =
        m.f.identity
            .sign_in_methods()
            .list(&member(&m, ada, 60))
            .await
            .unwrap();
    assert!(view.password.set && view.password.enabled);
    assert!(view.password.changed_at.is_some());
    assert_eq!(
        view.linkable
            .iter()
            .map(|l| l.slug.as_str())
            .collect::<Vec<_>>(),
        ["acme"]
    );
}

// (b)
#[tokio::test]
async fn unlinking_needs_a_fresh_sign_in_and_removes_the_identity_with_an_audit_event() {
    let m = multi_with(false, |c| c.password.enabled = true).await;
    let acme = m.provider("acme", &m.a, true).await;
    let ada = m.member(ADA, Role::Member).await;
    store_password(&m.f, ada, PASSWORD).await;
    link(&m, ada, acme, "ada-at-acme").await;
    let id: String = query_scalar("SELECT id::text FROM identity.user_identity")
        .fetch_one(m.f.test.admin())
        .await
        .unwrap();
    let service = m.f.identity.sign_in_methods();

    let r = service.unlink(&member(&m, ada, 3_600), &id).await;
    assert!(
        matches!(r, Err(IdentityError::Authz(AuthzError::StepUpRequired))),
        "{r:?}"
    );
    assert_eq!(identity_rows(&m, ada).await, 1);

    service.unlink(&member(&m, ada, 60), &id).await.unwrap();
    assert_eq!(identity_rows(&m, ada).await, 0);
    let events = m.f.sink.take();
    assert!(
        events.iter().any(|e| matches!(
            e,
            IdentityEvent::SignInMethodUnlinked { user_id, provider, .. }
                if *user_id == ada && provider == "acme"
        )),
        "{events:?}"
    );
}

#[tokio::test]
async fn the_last_usable_method_cannot_be_unlinked_and_another_persons_id_is_not_found() {
    let m = multi(false).await;
    let acme = m.provider("acme", &m.a, true).await;
    let ada = m.member(ADA, Role::Member).await;
    link(&m, ada, acme, "ada-at-acme").await;
    let id: String = query_scalar("SELECT id::text FROM identity.user_identity")
        .fetch_one(m.f.test.admin())
        .await
        .unwrap();
    let service = m.f.identity.sign_in_methods();

    // No password at all: the identity is the only way in.
    let r = service.unlink(&member(&m, ada, 60), &id).await;
    assert!(conflict(&r, "last_sign_in_method"), "{r:?}");
    assert_eq!(identity_rows(&m, ada).await, 1);

    // Another person's id and a malformed id are both 404.
    let r = service.unlink(&member(&m, support::TOM, 60), &id).await;
    assert!(matches!(r, Err(IdentityError::NotFound)), "{r:?}");
    for bad in ["not-a-uuid", "00000000-0000-7000-8000-000000000999"] {
        let r = service.unlink(&member(&m, ada, 60), bad).await;
        assert!(matches!(r, Err(IdentityError::NotFound)), "{bad}: {r:?}");
    }
    assert!(m.f.sink.take().is_empty(), "a refusal is no audit event");
}

// (h)
#[tokio::test]
async fn a_stored_password_does_not_count_while_password_sign_in_is_off() {
    let m = multi(false).await;
    let acme = m.provider("acme", &m.a, true).await;
    let ada = m.member(ADA, Role::Member).await;
    store_password(&m.f, ada, PASSWORD).await;
    link(&m, ada, acme, "ada-at-acme").await;
    let id: String = query_scalar("SELECT id::text FROM identity.user_identity")
        .fetch_one(m.f.test.admin())
        .await
        .unwrap();
    let r =
        m.f.identity
            .sign_in_methods()
            .unlink(&member(&m, ada, 60), &id)
            .await;
    assert!(conflict(&r, "last_sign_in_method"), "{r:?}");
}

#[tokio::test]
async fn an_identity_of_a_disabled_provider_does_not_count_either() {
    let m = multi(false).await;
    let acme = m.provider("acme", &m.a, true).await;
    let beta = m.provider("beta", &m.b, true).await;
    let ada = m.member(ADA, Role::Member).await;
    link(&m, ada, acme, "ada-at-acme").await;
    link(&m, ada, beta, "ada-at-beta").await;
    m.f.identity
        .set_auth_provider_enabled(&m.admin(), beta, false, None)
        .await
        .unwrap();
    let id: String =
        query_scalar("SELECT id::text FROM identity.user_identity WHERE provider_id = $1")
            .bind(acme)
            .fetch_one(m.f.test.admin())
            .await
            .unwrap();
    let r =
        m.f.identity
            .sign_in_methods()
            .unlink(&member(&m, ada, 60), &id)
            .await;
    assert!(
        conflict(&r, "last_sign_in_method"),
        "the disabled provider's link is not a way in: {r:?}"
    );
}

// (i)
#[tokio::test]
async fn two_simultaneous_unlinks_of_the_last_two_methods_leave_one() {
    let m = multi(false).await;
    let acme = m.provider("acme", &m.a, true).await;
    let beta = m.provider("beta", &m.b, true).await;
    let ada = m.member(ADA, Role::Member).await;
    link(&m, ada, acme, "ada-at-acme").await;
    link(&m, ada, beta, "ada-at-beta").await;
    let ids: Vec<String> =
        query_scalar("SELECT id::text FROM identity.user_identity ORDER BY provider_id")
            .fetch_all(m.f.test.admin())
            .await
            .unwrap();
    let service = m.f.identity.sign_in_methods();
    let cx = member(&m, ada, 60);
    let (a, b) = tokio::join!(service.unlink(&cx, &ids[0]), service.unlink(&cx, &ids[1]));
    let results = [a, b];
    assert_eq!(
        results.iter().filter(|r| r.is_ok()).count(),
        1,
        "{results:?}"
    );
    assert_eq!(
        results
            .iter()
            .filter(|r| conflict(r, "last_sign_in_method"))
            .count(),
        1,
        "{results:?}"
    );
    assert_eq!(identity_rows(&m, ada).await, 1);
}

// (g)
#[tokio::test]
async fn a_google_only_person_lists_google_and_unlinks_it_only_with_another_way_in() {
    let m = multi_with(true, |c| c.password.enabled = true).await;
    let ada = m.member(ADA, Role::Member).await;
    set_google_sub(&m, ada, Some("google-sub-ada")).await;
    let service = m.f.identity.sign_in_methods();

    let view = service.list(&member(&m, ada, 60)).await.unwrap();
    assert_eq!(view.identities.len(), 1, "{view:?}");
    let google = &view.identities[0];
    assert_eq!(google.id, "google", "the synthetic stable id");
    assert_eq!(google.provider_name, "Google");
    assert_eq!(google.preset, Some(Preset::Google));
    let created: wrapt_core::time::Timestamp =
        query_scalar("SELECT created_at FROM identity.\"user\" WHERE id = $1")
            .bind(ada.as_uuid())
            .fetch_one(m.f.test.admin())
            .await
            .unwrap();
    assert_eq!(
        google.linked_at, created,
        "no recorded link time: the account's"
    );
    assert!(
        view.linkable.is_empty(),
        "a linked Google is not offered again: {view:?}"
    );

    // The only usable method: refused, and google_sub is kept.
    let r = service.unlink(&member(&m, ada, 60), "google").await;
    assert!(conflict(&r, "last_sign_in_method"), "{r:?}");
    let sub: Option<String> =
        query_scalar("SELECT google_sub FROM identity.\"user\" WHERE id = $1")
            .bind(ada.as_uuid())
            .fetch_one(m.f.test.admin())
            .await
            .unwrap();
    assert_eq!(sub.as_deref(), Some("google-sub-ada"));

    // With a password (and password sign-in on) it goes.
    store_password(&m.f, ada, PASSWORD).await;
    service
        .unlink(&member(&m, ada, 60), "google")
        .await
        .unwrap();
    let sub: Option<String> =
        query_scalar("SELECT google_sub FROM identity.\"user\" WHERE id = $1")
            .bind(ada.as_uuid())
            .fetch_one(m.f.test.admin())
            .await
            .unwrap();
    assert_eq!(sub, None);
    let view = service.list(&member(&m, ada, 60)).await.unwrap();
    assert!(view.identities.is_empty());
    assert_eq!(
        view.linkable
            .iter()
            .map(|l| l.slug.as_str())
            .collect::<Vec<_>>(),
        ["google"],
        "Google can be linked again"
    );
    let r = service.unlink(&member(&m, ada, 60), "google").await;
    assert!(
        matches!(r, Err(IdentityError::NotFound)),
        "nothing left to unlink: {r:?}"
    );
}

// (f)
#[tokio::test]
async fn existing_identity_rows_get_distinct_ids_and_the_previous_sql_still_reads_and_writes() {
    let m = multi(false).await;
    let acme = m.provider("acme", &m.a, true).await;
    let ada = m.member(ADA, Role::Member).await;
    link(&m, ada, acme, "ada-at-acme").await;
    link(&m, support::TOM, acme, "tom-at-acme").await;
    let ids: Vec<Option<Uuid>> = query_scalar("SELECT id FROM identity.user_identity")
        .fetch_all(m.f.test.admin())
        .await
        .unwrap();
    assert!(ids.iter().all(Option::is_some));
    assert_ne!(ids[0], ids[1], "distinct ids");

    // The migration's backfill: a row without an id (as it was before) gets one when the
    // statement the migration runs is applied again.
    query("UPDATE identity.user_identity SET id = NULL WHERE subject = 'tom-at-acme'")
        .execute(m.f.test.admin())
        .await
        .unwrap();
    query("UPDATE identity.user_identity SET id = gen_random_uuid() WHERE id IS NULL")
        .execute(m.f.test.admin())
        .await
        .unwrap();
    let distinct: i64 = query_scalar("SELECT count(DISTINCT id) FROM identity.user_identity")
        .fetch_one(m.f.test.admin())
        .await
        .unwrap();
    assert_eq!(distinct, 2);

    // The previous binary's statements, frozen: the lookup by subject and the upsert that names
    // no `id` column. The default fills it, so a row it writes is addressable.
    let owner: Option<Uuid> = sqlx::query_scalar(
        "SELECT user_id FROM identity.user_identity WHERE provider_id = $1 AND subject = $2",
    )
    .bind(acme)
    .bind("ada-at-acme")
    .fetch_optional(m.f.test.admin())
    .await
    .unwrap();
    assert_eq!(owner, Some(ada.as_uuid()));
    let zoe = m.member("zoe2@wrapt.example", Role::Member).await;
    let written: Uuid = sqlx::query_scalar(
        "INSERT INTO identity.user_identity (provider_id, subject, user_id, created_at, last_login_at)
         VALUES ($1, $2, $3, now(), now())
         ON CONFLICT (provider_id, subject) DO UPDATE SET last_login_at = EXCLUDED.last_login_at
         RETURNING user_id",
    )
    .bind(acme)
    .bind("zoe-at-acme")
    .bind(zoe.as_uuid())
    .fetch_one(m.f.test.admin())
    .await
    .unwrap();
    assert_eq!(written, zoe.as_uuid());
    let id: Option<Uuid> =
        query_scalar("SELECT id FROM identity.user_identity WHERE subject = 'zoe-at-acme'")
            .fetch_one(m.f.test.admin())
            .await
            .unwrap();
    assert!(id.is_some(), "a row of the previous writer has an id");
    let view =
        m.f.identity
            .sign_in_methods()
            .list(&member(&m, zoe, 60))
            .await
            .unwrap();
    assert_eq!(view.identities.len(), 1);
}

// (n)
#[tokio::test]
async fn the_session_list_names_the_provider_of_an_oidc_session() {
    let m = multi(true).await;
    m.provider("acme-a", &m.a, true).await;
    m.provider("acme-b", &m.b, true).await;
    let ada = m.member(ADA, Role::Member).await;
    for (slug, issuer) in [("acme-a", &m.a), ("acme-b", &m.b)] {
        let r = sign_in(&m, slug, issuer).await;
        assert_eq!(r.status, http::StatusCode::SEE_OTHER, "{r:?}");
    }
    support::sign_in(&m.f, ada).await;
    let list =
        m.f.identity
            .sessions()
            .list_mine(&member_cx(&m.f, ada), None)
            .await
            .unwrap();
    let mut names: Vec<Option<String>> = list.iter().map(|s| s.provider_name.clone()).collect();
    names.sort();
    assert_eq!(
        names,
        [
            None,
            Some("Acme acme-a".to_owned()),
            Some("Acme acme-b".to_owned())
        ],
        "{list:?}"
    );
    assert!(
        list.iter()
            .filter(|s| s.sign_in_method.as_str() == "oidc")
            .all(|s| s.provider_name.is_some())
    );
}

// (o)
#[tokio::test]
async fn the_last_way_in_of_the_instance_cannot_be_disabled() {
    let m = multi(false).await;
    let acme = m.provider("acme", &m.a, true).await;
    let r =
        m.f.identity
            .set_auth_provider_enabled(&m.admin(), acme, false, None)
            .await;
    assert!(conflict(&r, "last_sign_in_method_instance"), "{r:?}");
    assert!(
        m.f.identity
            .effective_providers()
            .await
            .unwrap()
            .iter()
            .any(|p| p.slug == "acme" && p.enabled),
        "still enabled"
    );
    assert!(
        !m.f.sink
            .take()
            .iter()
            .any(|e| matches!(e, IdentityEvent::AuthProviderDisabled { .. })),
        "a refusal records no disable"
    );
}

#[tokio::test]
async fn with_password_sign_in_on_the_last_provider_can_be_disabled_but_not_the_password() {
    let m = multi_with(false, |c| c.password.enabled = true).await;
    let acme = m.provider("acme", &m.a, true).await;
    m.f.identity
        .set_auth_provider_enabled(&m.admin(), acme, false, None)
        .await
        .unwrap();
    // Now the password row is the only way in: turning it off is refused.
    let providers = m.f.identity.list_auth_providers(&m.admin()).await.unwrap();
    let password = providers.iter().find(|p| p.slug == "password").unwrap();
    let r =
        m.f.identity
            .set_auth_provider_enabled(&m.admin(), password.id.unwrap(), false, None)
            .await;
    assert!(conflict(&r, "last_sign_in_method_instance"), "{r:?}");
}

#[tokio::test]
async fn two_simultaneous_disables_of_the_last_two_providers_leave_one_enabled() {
    let m = multi(false).await;
    let a = m.provider("acme-a", &m.a, true).await;
    let b = m.provider("acme-b", &m.b, true).await;
    let cx = m.admin();
    let identity = &m.f.identity;
    let (x, y) = tokio::join!(
        identity.set_auth_provider_enabled(&cx, a, false, None),
        identity.set_auth_provider_enabled(&cx, b, false, None)
    );
    let results = [x, y];
    assert_eq!(
        results.iter().filter(|r| r.is_ok()).count(),
        1,
        "{results:?}"
    );
    assert_eq!(
        results
            .iter()
            .filter(|r| conflict(r, "last_sign_in_method_instance"))
            .count(),
        1,
        "{results:?}"
    );
    let enabled = identity
        .effective_providers()
        .await
        .unwrap()
        .iter()
        .filter(|p| p.slug.starts_with("acme-") && p.enabled)
        .count();
    assert_eq!(enabled, 1);
}

/// The id of the only identity row of the person in the table.
async fn only_identity_id(m: &Multi) -> String {
    query_scalar("SELECT id::text FROM identity.user_identity")
        .fetch_one(m.f.test.admin())
        .await
        .unwrap()
}

// OS6i: an enabled email link (row on, mail installed) is a way in for everyone.
#[tokio::test]
async fn the_last_identity_can_be_unlinked_while_the_email_link_is_on_and_mail_is_available() {
    let m = multi(false).await;
    let acme = m.provider("acme", &m.a, true).await;
    m.f.identity
        .set_magic_link_notifier(Arc::new(Fake::default()));
    enable(&m.f).await;
    let ada = m.member(ADA, Role::Member).await;
    link(&m, ada, acme, "ada-at-acme").await;
    let id = only_identity_id(&m).await;
    m.f.identity
        .sign_in_methods()
        .unlink(&member(&m, ada, 60), &id)
        .await
        .unwrap();
    assert_eq!(identity_rows(&m, ada).await, 0);
}

#[tokio::test]
async fn the_last_identity_stays_while_the_email_link_is_off() {
    let m = multi(false).await;
    let acme = m.provider("acme", &m.a, true).await;
    m.f.identity
        .set_magic_link_notifier(Arc::new(Fake::default()));
    let ada = m.member(ADA, Role::Member).await;
    link(&m, ada, acme, "ada-at-acme").await;
    let id = only_identity_id(&m).await;
    let r =
        m.f.identity
            .sign_in_methods()
            .unlink(&member(&m, ada, 60), &id)
            .await;
    assert!(conflict(&r, "last_sign_in_method"), "{r:?}");
}

#[tokio::test]
async fn the_last_identity_stays_while_mail_is_unavailable_on_this_node() {
    let m = multi(false).await;
    let acme = m.provider("acme", &m.a, true).await;
    m.f.identity
        .set_magic_link_notifier(Arc::new(Fake::default()));
    enable(&m.f).await;
    let ada = m.member(ADA, Role::Member).await;
    link(&m, ada, acme, "ada-at-acme").await;
    let id = only_identity_id(&m).await;
    // A node whose mail configuration is off: the row is there but the method cannot work.
    let (other, _sink) = support::another(&m.f, keyed(support::base_config()));
    let r = other
        .sign_in_methods()
        .unlink(&member(&m, ada, 60), &id)
        .await;
    assert!(conflict(&r, "last_sign_in_method"), "{r:?}");
    assert_eq!(identity_rows(&m, ada).await, 1);
}

#[tokio::test]
async fn the_last_provider_can_be_disabled_while_the_email_link_is_on() {
    let m = multi(false).await;
    let acme = m.provider("acme", &m.a, true).await;
    m.f.identity
        .set_magic_link_notifier(Arc::new(Fake::default()));
    enable(&m.f).await;
    m.f.identity
        .set_auth_provider_enabled(&m.admin(), acme, false, None)
        .await
        .unwrap();
}

#[tokio::test]
async fn the_email_link_cannot_be_turned_off_when_it_is_the_last_way_in() {
    let m = multi(false).await;
    let acme = m.provider("acme", &m.a, true).await;
    m.f.identity
        .set_magic_link_notifier(Arc::new(Fake::default()));
    enable(&m.f).await;
    m.f.identity
        .set_auth_provider_enabled(&m.admin(), acme, false, None)
        .await
        .unwrap();
    let list = m.f.identity.list_auth_providers(&m.admin()).await.unwrap();
    let magic = list
        .iter()
        .find(|p| p.slug == "magic_link")
        .and_then(|p| p.id)
        .unwrap();
    let r =
        m.f.identity
            .set_auth_provider_enabled(&m.admin(), magic, false, None)
            .await;
    assert!(conflict(&r, "last_sign_in_method_instance"), "{r:?}");
    assert!(m.f.identity.magic_link_enabled().await.unwrap(), "still on");
    // With another way in it can be turned off.
    m.f.identity
        .set_auth_provider_enabled(&m.admin(), acme, true, None)
        .await
        .unwrap();
    m.f.identity
        .set_auth_provider_enabled(&m.admin(), magic, false, None)
        .await
        .unwrap();
}

// OS6g-2 with OS6h: a registered passkey is a way in for its owner while the passkey method is on.

/// Registers a passkey row for `user` straight in the table (the ceremony is not under test).
async fn give_passkey(m: &Multi, user: UserId, credential: u8) {
    query(
        "INSERT INTO identity.passkey (id, user_id, name, credential_id, credential, created_at)
         VALUES ($1, $2, 'Laptop', $3, '{}'::jsonb, now())",
    )
    .bind(Uuid::now_v7())
    .bind(user.as_uuid())
    .bind(vec![credential])
    .execute(m.f.test.admin())
    .await
    .unwrap();
}

/// The operator's release flag on (a usable origin comes with the fixture's `localhost` origin).
fn flag_on(c: &mut wrapt_identity::IdentityConfig) {
    c.passkey.enabled = true;
}

/// The release flag on, with an origin WebAuthn cannot use (an IP address).
fn flag_on_unusable_origin(c: &mut wrapt_identity::IdentityConfig) {
    c.passkey.enabled = true;
    c.public_origin = url::Url::parse("http://127.0.0.1:5173").unwrap();
}

async fn passkey_method_id(m: &Multi) -> Uuid {
    query_scalar("SELECT id FROM identity.auth_provider WHERE kind = 'passkey'")
        .fetch_one(m.f.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn the_last_identity_can_be_unlinked_with_a_passkey_while_the_passkey_method_is_on() {
    let m = multi_with(false, flag_on).await;
    let acme = m.provider("acme", &m.a, true).await;
    support::passkey::enable_method(&m.f).await;
    let ada = m.member(ADA, Role::Member).await;
    link(&m, ada, acme, "ada-at-acme").await;
    give_passkey(&m, ada, 1).await;
    let id = only_identity_id(&m).await;
    m.f.identity
        .sign_in_methods()
        .unlink(&member(&m, ada, 60), &id)
        .await
        .unwrap();
    assert_eq!(identity_rows(&m, ada).await, 0);
}

#[tokio::test]
async fn a_passkey_is_no_way_in_while_the_passkey_method_is_off() {
    let m = multi_with(false, flag_on).await;
    let acme = m.provider("acme", &m.a, true).await;
    support::passkey::enable_method(&m.f).await;
    query("UPDATE identity.auth_provider SET enabled = false WHERE kind = 'passkey'")
        .execute(m.f.test.admin())
        .await
        .unwrap();
    let ada = m.member(ADA, Role::Member).await;
    link(&m, ada, acme, "ada-at-acme").await;
    give_passkey(&m, ada, 1).await;
    let id = only_identity_id(&m).await;
    let r =
        m.f.identity
            .sign_in_methods()
            .unlink(&member(&m, ada, 60), &id)
            .await;
    assert!(conflict(&r, "last_sign_in_method"), "{r:?}");
    assert_eq!(identity_rows(&m, ada).await, 1);
}

#[tokio::test]
async fn another_persons_passkey_is_no_way_in_for_the_caller() {
    let m = multi_with(false, flag_on).await;
    let acme = m.provider("acme", &m.a, true).await;
    support::passkey::enable_method(&m.f).await;
    let ada = m.member(ADA, Role::Member).await;
    let bob = m.member("bob@wrapt.example", Role::Member).await;
    link(&m, ada, acme, "ada-at-acme").await;
    give_passkey(&m, bob, 2).await;
    let id = only_identity_id(&m).await;
    let r =
        m.f.identity
            .sign_in_methods()
            .unlink(&member(&m, ada, 60), &id)
            .await;
    assert!(conflict(&r, "last_sign_in_method"), "{r:?}");
}

#[tokio::test]
async fn the_passkey_method_counts_as_a_way_in_for_the_instance_guard() {
    let m = multi_with(false, flag_on).await;
    let acme = m.provider("acme", &m.a, true).await;
    support::passkey::enable_method(&m.f).await;
    let passkey = passkey_method_id(&m).await;
    // The last other provider can go while passkeys are on.
    m.f.identity
        .set_auth_provider_enabled(&m.admin(), acme, false, None)
        .await
        .unwrap();
    // The passkey method is now the last way in: it cannot be turned off.
    let r =
        m.f.identity
            .set_auth_provider_enabled(&m.admin(), passkey, false, None)
            .await;
    assert!(conflict(&r, "last_sign_in_method_instance"), "{r:?}");
    assert_eq!(passkey_method_id(&m).await, passkey, "the row is kept");
    // With another way in it can be turned off (and the row goes, OS6h).
    m.f.identity
        .set_auth_provider_enabled(&m.admin(), acme, true, None)
        .await
        .unwrap();
    m.f.identity
        .set_auth_provider_enabled(&m.admin(), passkey, false, None)
        .await
        .unwrap();
}

// OS6g-4 S4(a): a passkey is a way in only when it is usable: the operator flag, a usable relying
// party and the enabled row, like `passkey_enabled` and `GET /auth/options`.

#[tokio::test]
async fn a_stale_passkey_row_with_the_flag_off_is_no_way_in_for_the_instance_guard() {
    let m = multi(false).await; // the flag is off
    let acme = m.provider("acme", &m.a, true).await;
    support::passkey::enable_method(&m.f).await; // a stale enabled row
    let r =
        m.f.identity
            .set_auth_provider_enabled(&m.admin(), acme, false, None)
            .await;
    assert!(conflict(&r, "last_sign_in_method_instance"), "{r:?}");
}

#[tokio::test]
async fn an_unusable_origin_makes_the_passkey_no_way_in_for_the_instance_guard() {
    let m = multi_with(false, flag_on_unusable_origin).await;
    let acme = m.provider("acme", &m.a, true).await;
    support::passkey::enable_method(&m.f).await;
    let r =
        m.f.identity
            .set_auth_provider_enabled(&m.admin(), acme, false, None)
            .await;
    assert!(conflict(&r, "last_sign_in_method_instance"), "{r:?}");
}

#[tokio::test]
async fn the_email_link_cannot_be_turned_off_with_only_a_stale_passkey_row_beside_it() {
    let m = multi(false).await;
    m.f.identity
        .set_magic_link_notifier(Arc::new(Fake::default()));
    support::passkey::enable_method(&m.f).await;
    enable(&m.f).await;
    let link_id =
        m.f.identity
            .list_auth_providers(&m.admin())
            .await
            .unwrap()
            .into_iter()
            .find(|p| p.kind == wrapt_identity::ProviderKind::MagicLink)
            .and_then(|p| p.id)
            .unwrap();
    let r =
        m.f.identity
            .set_auth_provider_enabled(&m.admin(), link_id, false, None)
            .await;
    assert!(conflict(&r, "last_sign_in_method_instance"), "{r:?}");
}

#[tokio::test]
async fn a_stale_passkey_row_with_the_flag_off_is_no_way_in_for_a_person() {
    let m = multi(false).await;
    let acme = m.provider("acme", &m.a, true).await;
    support::passkey::enable_method(&m.f).await;
    let ada = m.member(ADA, Role::Member).await;
    link(&m, ada, acme, "ada-at-acme").await;
    give_passkey(&m, ada, 1).await;
    let id = only_identity_id(&m).await;
    let r =
        m.f.identity
            .sign_in_methods()
            .unlink(&member(&m, ada, 60), &id)
            .await;
    assert!(conflict(&r, "last_sign_in_method"), "{r:?}");
    assert_eq!(identity_rows(&m, ada).await, 1);
}

#[tokio::test]
async fn an_unusable_origin_makes_the_passkey_no_way_in_for_a_person() {
    let m = multi_with(false, flag_on_unusable_origin).await;
    let acme = m.provider("acme", &m.a, true).await;
    support::passkey::enable_method(&m.f).await;
    let ada = m.member(ADA, Role::Member).await;
    link(&m, ada, acme, "ada-at-acme").await;
    give_passkey(&m, ada, 1).await;
    let id = only_identity_id(&m).await;
    let r =
        m.f.identity
            .sign_in_methods()
            .unlink(&member(&m, ada, 60), &id)
            .await;
    assert!(conflict(&r, "last_sign_in_method"), "{r:?}");
}
