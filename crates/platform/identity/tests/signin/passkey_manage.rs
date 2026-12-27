//! Managing passkeys (OS6h plan T6, P7): list, rename and remove, the browser-session and freshness
//! rules, another person's passkey, the audit events, and the rule that the last usable sign-in
//! method cannot be removed. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use sqlx::{query, query_scalar};
use support::fake_issuer::FakeIssuer;
use support::magic::{Fake, enable as enable_magic};
use support::passkey::{enable_method, enabled_config, env, refusal, register};
use support::password::store_password;
use support::virtual_authenticator::VirtualAuthenticator;
use support::web::google_config;
use support::{
    Fixture, MAYA, TOM, ZOE, admin_cx, advance, cx_with, fixture_with, member_cx, seeds,
};
use uuid::Uuid;
use wrapt_authz::AuthzError;
use wrapt_config::Secret;
use wrapt_core::principal::{PrincipalKind, Role};
use wrapt_identity::passkey::{NAME_MAX, PasskeyError};
use wrapt_identity::{IdentityConfig, IdentityError, IdentityEvent, NewAuthProvider};

const ORIGIN: &str = "https://wrapt.example";

fn va() -> VirtualAuthenticator {
    VirtualAuthenticator::new(ORIGIN)
}

async fn count(f: &Fixture, user: wrapt_core::id::UserId) -> i64 {
    query_scalar("SELECT count(*) FROM identity.passkey WHERE user_id = $1")
        .bind(user.as_uuid())
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

fn password_on() -> IdentityConfig {
    let mut c = enabled_config();
    c.password.enabled = true;
    c
}

async fn env_with(c: IdentityConfig) -> Fixture {
    let f = fixture_with(c, vec![]).await;
    f.identity.seed_users(&seeds()).await.unwrap();
    enable_method(&f).await;
    f
}

// ---- list ----

#[tokio::test]
async fn the_list_shows_the_callers_passkeys_with_names_and_dates_only() {
    let f = env().await;
    let a = register(&f, TOM, &mut va()).await;
    advance(&f, 5);
    let b = register(&f, TOM, &mut va()).await;
    let _other = register(&f, MAYA, &mut va()).await;
    let list = f
        .identity
        .passkeys()
        .list(&member_cx(&f, TOM))
        .await
        .unwrap();
    assert!(list.enabled && list.supported);
    let ids: Vec<Uuid> = list.items.iter().map(|p| p.id).collect();
    assert_eq!(ids, vec![a, b], "oldest first, only Tom's");
    assert_eq!(list.items[0].name, "Passkey 1");
    assert_eq!(list.items[1].name, "Passkey 2");
    assert!(list.items.iter().all(|p| p.last_used_at.is_none()));
}

#[tokio::test]
async fn the_list_is_available_while_the_method_is_off_and_says_so() {
    let f = env().await;
    register(&f, TOM, &mut va()).await;
    query("DELETE FROM identity.auth_provider WHERE kind = 'passkey'")
        .execute(f.test.admin())
        .await
        .unwrap();
    let list = f
        .identity
        .passkeys()
        .list(&member_cx(&f, TOM))
        .await
        .unwrap();
    assert!(!list.enabled);
    assert!(list.supported);
    assert_eq!(list.items.len(), 1, "a retained credential is still listed");
}

#[tokio::test]
async fn the_list_of_a_person_with_none_is_empty_and_a_pat_may_read_it() {
    let f = env().await;
    let pat = cx_with(&f, TOM, Role::Member, PrincipalKind::Pat, None);
    let list = f.identity.passkeys().list(&pat).await.unwrap();
    assert!(list.items.is_empty());
}

#[tokio::test]
async fn an_unusable_origin_is_reported_as_unsupported() {
    let mut c = IdentityConfig::new(url::Url::parse("https://192.0.2.7").unwrap());
    c.workspace_domains = vec!["wrapt.example".to_owned()];
    c.passkey.enabled = true;
    let f = env_with(c).await;
    let list = f
        .identity
        .passkeys()
        .list(&member_cx(&f, TOM))
        .await
        .unwrap();
    assert!(list.enabled && !list.supported);
}

// ---- rename ----

#[tokio::test]
async fn rename_changes_the_name_audits_its_length_and_never_its_content() {
    let f = env().await;
    let id = register(&f, TOM, &mut va()).await;
    f.sink.take();
    let view = f
        .identity
        .passkeys()
        .rename(&member_cx(&f, TOM), id, "  Work laptop  ")
        .await
        .unwrap();
    assert_eq!(view.name, "Work laptop");
    assert_eq!(view.id, id);
    let stored: String = query_scalar("SELECT name FROM identity.passkey WHERE id = $1")
        .bind(id)
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(stored, "Work laptop");
    let events = f.sink.take();
    assert!(
        events.iter().any(|e| matches!(
            e,
            IdentityEvent::PasskeyRenamed { user_id, passkey_id, name_len: 11 }
                if *user_id == TOM && *passkey_id == id
        )),
        "{events:?}"
    );
    assert!(!format!("{events:?}").contains("Work laptop"));
}

#[tokio::test]
async fn rename_validates_the_name_like_registration() {
    let f = env().await;
    let id = register(&f, TOM, &mut va()).await;
    let cx = member_cx(&f, TOM);
    for bad in ["", "   ", "tab\there", &"x".repeat(NAME_MAX + 1)] {
        let e = f
            .identity
            .passkeys()
            .rename(&cx, id, bad)
            .await
            .unwrap_err();
        assert_eq!(refusal(&e), Some(PasskeyError::InvalidName), "{bad:?}");
    }
    let ok = "y".repeat(NAME_MAX);
    f.identity.passkeys().rename(&cx, id, &ok).await.unwrap();
}

#[tokio::test]
async fn rename_of_another_persons_or_an_unknown_passkey_is_not_found() {
    let f = env().await;
    let mine = register(&f, MAYA, &mut va()).await;
    for id in [mine, Uuid::now_v7()] {
        let e = f
            .identity
            .passkeys()
            .rename(&member_cx(&f, TOM), id, "Mine now")
            .await
            .unwrap_err();
        assert!(matches!(e, IdentityError::NotFound), "{e:?}");
    }
    // Not even an admin manages another person's passkeys.
    let e = f
        .identity
        .passkeys()
        .rename(&admin_cx(&f, ZOE, 60), mine, "Zoe's now")
        .await
        .unwrap_err();
    assert!(matches!(e, IdentityError::NotFound), "{e:?}");
    let name: String = query_scalar("SELECT name FROM identity.passkey WHERE id = $1")
        .bind(mine)
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(name, "Passkey 1");
}

#[tokio::test]
async fn rename_and_remove_need_a_browser_session() {
    let f = env().await;
    let id = register(&f, TOM, &mut va()).await;
    for kind in [PrincipalKind::Pat, PrincipalKind::ServiceAccount] {
        let cx = cx_with(&f, TOM, Role::Member, kind, Some(60));
        let e = f
            .identity
            .passkeys()
            .rename(&cx, id, "x")
            .await
            .unwrap_err();
        assert!(matches!(e, IdentityError::Forbidden(_)), "{e:?}");
        let e = f.identity.passkeys().remove(&cx, id).await.unwrap_err();
        assert!(
            matches!(e, IdentityError::Forbidden(_) | IdentityError::Authz(_)),
            "{e:?}"
        );
    }
    assert_eq!(count(&f, TOM).await, 1);
}

#[tokio::test]
async fn rename_works_while_the_method_is_off() {
    let f = env().await;
    let id = register(&f, TOM, &mut va()).await;
    query("DELETE FROM identity.auth_provider WHERE kind = 'passkey'")
        .execute(f.test.admin())
        .await
        .unwrap();
    f.identity
        .passkeys()
        .rename(&member_cx(&f, TOM), id, "Retained")
        .await
        .unwrap();
}

// ---- remove ----

#[tokio::test]
async fn remove_needs_a_fresh_sign_in() {
    let f = env_with(password_on()).await;
    store_password(&f, TOM, support::password::PASSWORD).await;
    let a = register(&f, TOM, &mut va()).await;
    let stale = cx_with(&f, TOM, Role::Member, PrincipalKind::Session, Some(20 * 60));
    let e = f.identity.passkeys().remove(&stale, a).await.unwrap_err();
    assert!(
        matches!(e, IdentityError::Authz(AuthzError::StepUpRequired)),
        "{e:?}"
    );
    assert_eq!(count(&f, TOM).await, 1);
}

#[tokio::test]
async fn remove_deletes_the_passkey_and_audits_it() {
    let f = env().await;
    let a = register(&f, TOM, &mut va()).await;
    let b = register(&f, TOM, &mut va()).await;
    f.sink.take();
    f.identity
        .passkeys()
        .remove(&member_cx(&f, TOM), a)
        .await
        .unwrap();
    assert_eq!(count(&f, TOM).await, 1);
    let left: Uuid = query_scalar("SELECT id FROM identity.passkey WHERE user_id = $1")
        .bind(TOM.as_uuid())
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(left, b);
    let events = f.sink.take();
    assert!(
        events.iter().any(|e| matches!(
            e,
            IdentityEvent::PasskeyRemoved { user_id, passkey_id }
                if *user_id == TOM && *passkey_id == a
        )),
        "{events:?}"
    );
}

#[tokio::test]
async fn remove_of_another_persons_passkey_is_not_found_and_changes_nothing() {
    let f = env().await;
    let theirs = register(&f, MAYA, &mut va()).await;
    register(&f, TOM, &mut va()).await;
    let e = f
        .identity
        .passkeys()
        .remove(&member_cx(&f, TOM), theirs)
        .await
        .unwrap_err();
    assert!(matches!(e, IdentityError::NotFound), "{e:?}");
    let e = f
        .identity
        .passkeys()
        .remove(&member_cx(&f, TOM), Uuid::now_v7())
        .await
        .unwrap_err();
    assert!(matches!(e, IdentityError::NotFound), "{e:?}");
    assert_eq!(count(&f, MAYA).await, 1);
}

#[tokio::test]
async fn remove_works_while_the_method_is_off() {
    let f = env_with(password_on()).await;
    store_password(&f, TOM, support::password::PASSWORD).await;
    let a = register(&f, TOM, &mut va()).await;
    query("DELETE FROM identity.auth_provider WHERE kind = 'passkey'")
        .execute(f.test.admin())
        .await
        .unwrap();
    f.identity
        .passkeys()
        .remove(&member_cx(&f, TOM), a)
        .await
        .unwrap();
    assert_eq!(count(&f, TOM).await, 0);
}

// ---- the last usable sign-in method ----

#[tokio::test]
async fn the_only_passkey_and_no_other_method_cannot_be_removed() {
    let f = env().await;
    let a = register(&f, TOM, &mut va()).await;
    f.sink.take();
    let e = f
        .identity
        .passkeys()
        .remove(&member_cx(&f, TOM), a)
        .await
        .unwrap_err();
    assert_eq!(refusal(&e), Some(PasskeyError::LastSignInMethod), "{e:?}");
    assert_eq!(PasskeyError::LastSignInMethod.code(), "last_sign_in_method");
    assert_eq!(
        wrapt_core::HasErrorCode::error_code(&e),
        wrapt_core::ErrorCode::Conflict
    );
    assert_eq!(count(&f, TOM).await, 1);
    assert!(f.sink.take().is_empty(), "a refusal records no removal");
}

#[tokio::test]
async fn the_only_passkey_cannot_be_removed_while_the_method_is_off_either() {
    // OS6g-4 S4(b): turning the method back on makes the passkey a way in again and removal cannot
    // be undone, so the guard applies while the method is off.
    let f = env().await;
    let a = register(&f, TOM, &mut va()).await;
    query("DELETE FROM identity.auth_provider WHERE kind = 'passkey'")
        .execute(f.test.admin())
        .await
        .unwrap();
    let e = f
        .identity
        .passkeys()
        .remove(&member_cx(&f, TOM), a)
        .await
        .unwrap_err();
    assert_eq!(refusal(&e), Some(PasskeyError::LastSignInMethod), "{e:?}");
    assert_eq!(count(&f, TOM).await, 1);
}

#[tokio::test]
async fn with_two_passkeys_one_can_go_and_then_the_last_is_protected() {
    let f = env().await;
    let a = register(&f, TOM, &mut va()).await;
    let b = register(&f, TOM, &mut va()).await;
    let cx = member_cx(&f, TOM);
    f.identity.passkeys().remove(&cx, a).await.unwrap();
    let e = f.identity.passkeys().remove(&cx, b).await.unwrap_err();
    assert_eq!(refusal(&e), Some(PasskeyError::LastSignInMethod));
}

#[tokio::test]
async fn a_password_counts_only_while_the_password_provider_is_enabled() {
    // Password sign-in off: the credential row is not a usable method.
    let f = env().await;
    store_password(&f, TOM, support::password::PASSWORD).await;
    let a = register(&f, TOM, &mut va()).await;
    let e = f
        .identity
        .passkeys()
        .remove(&member_cx(&f, TOM), a)
        .await
        .unwrap_err();
    assert_eq!(refusal(&e), Some(PasskeyError::LastSignInMethod), "{e:?}");

    // Password sign-in on, a credential set: usable.
    let g = env_with(password_on()).await;
    store_password(&g, TOM, support::password::PASSWORD).await;
    let a = register(&g, TOM, &mut va()).await;
    g.identity
        .passkeys()
        .remove(&member_cx(&g, TOM), a)
        .await
        .unwrap();
    assert_eq!(count(&g, TOM).await, 0);
}

#[tokio::test]
async fn password_sign_in_on_without_a_credential_is_not_a_method() {
    let f = env_with(password_on()).await;
    let a = register(&f, TOM, &mut va()).await;
    store_password(&f, MAYA, support::password::PASSWORD).await;
    let e = f
        .identity
        .passkeys()
        .remove(&member_cx(&f, TOM), a)
        .await
        .unwrap_err();
    assert_eq!(refusal(&e), Some(PasskeyError::LastSignInMethod), "{e:?}");
}

#[tokio::test]
async fn a_linked_identity_counts_only_through_an_enabled_configured_provider() {
    let mut c = enabled_config();
    c.provider_secret_key = Some(Secret::new(STANDARD.encode([7_u8; 32])));
    let f = env_with(c).await;
    let admin = admin_cx(&f, MAYA, 60);
    let provider = f
        .identity
        .create_auth_provider(
            &admin,
            NewAuthProvider::oidc("acme", "Acme", "https://idp.example", "client-1"),
        )
        .await
        .unwrap()
        .id
        .unwrap();
    query(
        "INSERT INTO identity.user_identity (provider_id, subject, user_id, created_at) \
         VALUES ($1, 'subject-of-tom', $2, now())",
    )
    .bind(provider)
    .bind(TOM.as_uuid())
    .execute(f.test.admin())
    .await
    .unwrap();
    let a = register(&f, TOM, &mut va()).await;
    let cx = member_cx(&f, TOM);

    // Created off: not usable.
    let e = f.identity.passkeys().remove(&cx, a).await.unwrap_err();
    assert_eq!(refusal(&e), Some(PasskeyError::LastSignInMethod), "{e:?}");
    // Enabled but without a client secret: not configured, not usable.
    f.identity
        .set_auth_provider_enabled(&admin, provider, true, None)
        .await
        .unwrap();
    let e = f.identity.passkeys().remove(&cx, a).await.unwrap_err();
    assert_eq!(refusal(&e), Some(PasskeyError::LastSignInMethod), "{e:?}");
    // Configured and enabled: usable.
    f.identity
        .set_auth_provider_secret(&admin, provider, Secret::new("s3cret"), None)
        .await
        .unwrap();
    f.identity.passkeys().remove(&cx, a).await.unwrap();
    assert_eq!(count(&f, TOM).await, 0);
}

#[tokio::test]
async fn a_google_link_counts_while_google_is_configured_and_enabled() {
    let issuer = FakeIssuer::start().await;
    let mut c = google_config(ORIGIN, &issuer);
    c.passkey.enabled = true;
    let f = env_with(c).await;
    query(r#"UPDATE identity."user" SET google_sub = 'google-sub-of-tom' WHERE id = $1"#)
        .bind(TOM.as_uuid())
        .execute(f.test.admin())
        .await
        .unwrap();
    let a = register(&f, TOM, &mut va()).await;
    let cx = member_cx(&f, TOM);
    // An admin switches Google off: the link is no longer a usable method.
    let admin = admin_cx(&f, MAYA, 60);
    let google = f
        .identity
        .list_auth_providers(&admin)
        .await
        .unwrap()
        .into_iter()
        .find(|p| p.slug == "google")
        .unwrap();
    f.identity
        .set_auth_provider_enabled(&admin, google.id.unwrap(), false, None)
        .await
        .unwrap();
    let e = f.identity.passkeys().remove(&cx, a).await.unwrap_err();
    assert_eq!(refusal(&e), Some(PasskeyError::LastSignInMethod), "{e:?}");
    f.identity
        .set_auth_provider_enabled(&admin, google.id.unwrap(), true, None)
        .await
        .unwrap();
    f.identity.passkeys().remove(&cx, a).await.unwrap();
}

#[tokio::test]
async fn two_concurrent_removals_cannot_both_remove_the_last_usable_credential() {
    let f = env().await;
    let a = register(&f, TOM, &mut va()).await;
    let b = register(&f, TOM, &mut va()).await;
    let cx = member_cx(&f, TOM);
    let (p1, p2) = (f.identity.passkeys(), f.identity.passkeys());
    let (ra, rb) = tokio::join!(p1.remove(&cx, a), p2.remove(&cx, b));
    let ok = [&ra, &rb].iter().filter(|r| r.is_ok()).count();
    assert_eq!(ok, 1, "{ra:?} {rb:?}");
    let refused = [ra, rb].into_iter().find_map(Result::err).unwrap();
    assert_eq!(refusal(&refused), Some(PasskeyError::LastSignInMethod));
    assert_eq!(count(&f, TOM).await, 1);
}

// ---- the emailed link as a way in (OS6i) ----

#[tokio::test]
async fn an_enabled_magic_link_method_counts_as_another_way_in() {
    let f = env().await;
    f.identity
        .set_magic_link_notifier(Arc::new(Fake::default()));
    enable_magic(&f).await;
    let a = register(&f, TOM, &mut va()).await;
    f.identity
        .passkeys()
        .remove(&member_cx(&f, TOM), a)
        .await
        .unwrap();
    assert_eq!(count(&f, TOM).await, 0);
}

#[tokio::test]
async fn a_magic_link_that_is_off_or_cannot_send_mail_is_not_a_way_in() {
    // Off: the notifier is installed but an administrator never enabled the entry.
    let f = env().await;
    f.identity
        .set_magic_link_notifier(Arc::new(Fake::default()));
    let a = register(&f, TOM, &mut va()).await;
    let e = f
        .identity
        .passkeys()
        .remove(&member_cx(&f, TOM), a)
        .await
        .unwrap_err();
    assert_eq!(refusal(&e), Some(PasskeyError::LastSignInMethod), "{e:?}");
    assert_eq!(count(&f, TOM).await, 1);

    // On, then off again: the entry is gone and the last passkey is protected once more.
    enable_magic(&f).await;
    let admin = admin_cx(&f, MAYA, 60);
    let id = f
        .identity
        .list_auth_providers(&admin)
        .await
        .unwrap()
        .iter()
        .find(|p| p.kind == wrapt_identity::ProviderKind::MagicLink)
        .and_then(|p| p.id)
        .unwrap();
    f.identity
        .set_auth_provider_enabled(&admin, id, false, None)
        .await
        .unwrap();
    let e = f
        .identity
        .passkeys()
        .remove(&member_cx(&f, TOM), a)
        .await
        .unwrap_err();
    assert_eq!(refusal(&e), Some(PasskeyError::LastSignInMethod), "{e:?}");

    // No entry at all (an instance without mail has no notifier, so the entry cannot be enabled): not a way in.
    let g = env().await;
    let b = register(&g, TOM, &mut va()).await;
    let e = g
        .identity
        .passkeys()
        .remove(&member_cx(&g, TOM), b)
        .await
        .unwrap_err();
    assert_eq!(refusal(&e), Some(PasskeyError::LastSignInMethod), "{e:?}");
}
