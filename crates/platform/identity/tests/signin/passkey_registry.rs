//! The passkey method in the provider registry (OS6h plan T6, P8, P9): no row until an admin enables
//! it, the release flag and the origin gate the enable, disabling deletes the row, and the method is
//! on only while both the flag and the row say so. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use sqlx::query_scalar;
use support::passkey::enabled_config;
use support::{
    Fixture, MAYA, TOM, admin_cx, cx_with, fixture_with, https_config, member_cx, seeds,
};
use url::Url;
use wrapt_authz::AuthzError;
use wrapt_core::principal::{PrincipalKind, Role};
use wrapt_identity::{
    IdentityConfig, IdentityError, NewAuthProvider, ProviderKind, UpdateAuthProvider,
};

async fn env(config: IdentityConfig) -> Fixture {
    let f = fixture_with(config, vec![]).await;
    f.identity.seed_users(&seeds()).await.unwrap();
    f
}

async fn rows(f: &Fixture) -> i64 {
    query_scalar("SELECT count(*) FROM identity.auth_provider WHERE kind = 'passkey'")
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

fn conflict(e: &IdentityError) -> Option<&'static str> {
    match e {
        IdentityError::Conflict(code) => Some(code),
        _ => None,
    }
}

#[tokio::test]
async fn listing_and_reading_never_create_the_passkey_row() {
    let f = env(enabled_config()).await;
    let cx = admin_cx(&f, MAYA, 60);
    let list = f.identity.list_auth_providers(&cx).await.unwrap();
    assert!(list.iter().all(|p| p.kind != ProviderKind::Passkey));
    for p in &list {
        if let Some(id) = p.id {
            f.identity.get_auth_provider(&cx, id).await.unwrap();
        }
    }
    f.identity.effective_providers().await.unwrap();
    assert_eq!(rows(&f).await, 0);
    assert!(!f.identity.passkey_enabled().await.unwrap());
}

#[tokio::test]
async fn the_flag_alone_does_not_turn_the_method_on() {
    let f = env(enabled_config()).await;
    assert!(f.identity.config().passkey.enabled);
    assert!(!f.identity.passkey_enabled().await.unwrap());
}

#[tokio::test]
async fn enabling_needs_the_release_flag() {
    let f = env(https_config()).await;
    let e = f
        .identity
        .create_auth_provider(&admin_cx(&f, MAYA, 60), NewAuthProvider::passkey())
        .await
        .unwrap_err();
    assert_eq!(conflict(&e), Some("passkey_not_released"), "{e:?}");
    assert_eq!(rows(&f).await, 0);
}

#[tokio::test]
async fn enabling_needs_a_usable_origin() {
    let mut c = IdentityConfig::new(Url::parse("https://192.0.2.7").unwrap());
    c.workspace_domains = vec!["wrapt.example".to_owned()];
    c.passkey.enabled = true;
    let f = env(c).await;
    let e = f
        .identity
        .create_auth_provider(&admin_cx(&f, MAYA, 60), NewAuthProvider::passkey())
        .await
        .unwrap_err();
    assert_eq!(conflict(&e), Some("passkey_origin_unsupported"), "{e:?}");
    assert_eq!(rows(&f).await, 0);
}

#[tokio::test]
async fn enabling_needs_an_admin_with_a_fresh_sign_in() {
    let f = env(enabled_config()).await;
    let e = f
        .identity
        .create_auth_provider(&member_cx(&f, TOM), NewAuthProvider::passkey())
        .await
        .unwrap_err();
    assert!(matches!(e, IdentityError::NotFound), "{e:?}");
    let e = f
        .identity
        .create_auth_provider(&admin_cx(&f, MAYA, 20 * 60), NewAuthProvider::passkey())
        .await
        .unwrap_err();
    assert!(
        matches!(e, IdentityError::Authz(AuthzError::StepUpRequired)),
        "{e:?}"
    );
    let pat = cx_with(&f, MAYA, Role::Admin, PrincipalKind::Pat, Some(60));
    let e = f
        .identity
        .create_auth_provider(&pat, NewAuthProvider::passkey())
        .await
        .unwrap_err();
    assert!(matches!(e, IdentityError::Authz(_)), "{e:?}");
    assert_eq!(rows(&f).await, 0);
}

#[tokio::test]
async fn enabling_creates_one_enabled_row_and_audits_it_and_a_second_enable_conflicts() {
    let f = env(enabled_config()).await;
    let cx = admin_cx(&f, MAYA, 60);
    let p = f
        .identity
        .create_auth_provider(&cx, NewAuthProvider::passkey())
        .await
        .unwrap();
    assert_eq!(p.kind, ProviderKind::Passkey);
    assert_eq!(p.slug, "passkey");
    assert!(p.enabled);
    assert!(p.id.is_some());
    assert!(p.issuer_url.is_none() && p.client_id.is_none() && !p.has_secret);
    assert!(f.identity.passkey_enabled().await.unwrap());
    assert_eq!(rows(&f).await, 1);
    let events = f.sink.events();
    assert!(
        events
            .iter()
            .any(|e| format!("{e:?}").contains("AuthProviderCreated")
                && format!("{e:?}").contains("passkey")),
        "{events:?}"
    );

    let e = f
        .identity
        .create_auth_provider(&cx, NewAuthProvider::passkey())
        .await
        .unwrap_err();
    assert_eq!(conflict(&e), Some("provider_exists"), "{e:?}");
    assert_eq!(rows(&f).await, 1);
    // The listing now shows it, enabled.
    let list = f.identity.list_auth_providers(&cx).await.unwrap();
    assert!(
        list.iter()
            .any(|p| p.kind == ProviderKind::Passkey && p.enabled)
    );
}

#[tokio::test]
async fn disabling_deletes_the_row_and_turns_the_method_off() {
    let f = env(enabled_config()).await;
    let cx = admin_cx(&f, MAYA, 60);
    let p = f
        .identity
        .create_auth_provider(&cx, NewAuthProvider::passkey())
        .await
        .unwrap();
    let id = p.id.unwrap();
    // Passkeys are a way in, so turning them off needs another one (OS6g-2's instance guard).
    support::magic::keep_a_way_in(&f).await;
    let off = f
        .identity
        .set_auth_provider_enabled(&cx, id, false, None)
        .await
        .unwrap();
    assert!(!off.enabled);
    assert_eq!(rows(&f).await, 0, "no disabled row is left behind");
    assert!(!f.identity.passkey_enabled().await.unwrap());
    let events = f.sink.events();
    assert!(
        events
            .iter()
            .any(|e| format!("{e:?}").contains("AuthProviderDisabled")),
        "{events:?}"
    );
    // Enabling again works; enabling an enabled row is a no-op that keeps the row.
    let again = f
        .identity
        .create_auth_provider(&cx, NewAuthProvider::passkey())
        .await
        .unwrap();
    let same = f
        .identity
        .set_auth_provider_enabled(&cx, again.id.unwrap(), true, None)
        .await
        .unwrap();
    assert!(same.enabled);
    assert_eq!(rows(&f).await, 1);
}

#[tokio::test]
async fn an_update_never_leaves_a_disabled_passkey_row() {
    let f = env(enabled_config()).await;
    let cx = admin_cx(&f, MAYA, 60);
    let id = f
        .identity
        .create_auth_provider(&cx, NewAuthProvider::passkey())
        .await
        .unwrap()
        .id
        .unwrap();
    // The only changes an update offers keep the row enabled, and credential fields are refused.
    let e = f
        .identity
        .update_auth_provider(
            &cx,
            id,
            UpdateAuthProvider {
                client_id: Some("x".to_owned()),
                ..UpdateAuthProvider::default()
            },
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(e, IdentityError::Invalid(_)), "{e:?}");
    let renamed = f
        .identity
        .update_auth_provider(
            &cx,
            id,
            UpdateAuthProvider {
                display_name: Some("Passkeys and security keys".to_owned()),
                ..UpdateAuthProvider::default()
            },
            None,
        )
        .await
        .unwrap();
    assert!(renamed.enabled);
    assert!(f.identity.passkey_enabled().await.unwrap());
    let enabled: Option<bool> =
        query_scalar("SELECT enabled FROM identity.auth_provider WHERE kind = 'passkey'")
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(enabled, Some(true));
}

#[tokio::test]
async fn the_flag_off_turns_an_existing_row_off() {
    // An operator can pull the release flag back: the row stays, the method is off.
    let mut c = enabled_config();
    c.passkey.enabled = false;
    let off = fixture_with(c, vec![]).await;
    support::passkey::enable_method(&off).await;
    assert!(!off.identity.passkey_enabled().await.unwrap());
}

#[tokio::test]
async fn a_passkey_row_with_no_choice_counts_as_off() {
    let f = env(enabled_config()).await;
    sqlx::query(
        "INSERT INTO identity.auth_provider (id, slug, kind, display_name, created_at, updated_at) \
         VALUES (gen_random_uuid(), 'passkey', 'passkey', 'Passkeys', now(), now())",
    )
    .execute(f.test.admin())
    .await
    .unwrap();
    assert!(!f.identity.passkey_enabled().await.unwrap());
}

#[tokio::test]
async fn enabling_answers_passkey_slug_taken_when_an_oidc_provider_holds_the_slug() {
    let f = env(enabled_config()).await;
    // An OIDC provider that took the slug before this release (valid then), straight in the table.
    sqlx::query(
        "INSERT INTO identity.auth_provider (id, slug, kind, display_name, issuer_url, client_id, created_at, updated_at) \
         VALUES (gen_random_uuid(), 'passkey', 'oidc', 'Old', 'https://idp.example', 'c', now(), now())",
    )
    .execute(f.test.admin())
    .await
    .unwrap();
    let e = f
        .identity
        .create_auth_provider(&admin_cx(&f, MAYA, 60), NewAuthProvider::passkey())
        .await
        .unwrap_err();
    assert_eq!(conflict(&e), Some("passkey_slug_taken"), "{e:?}");
    assert_eq!(rows(&f).await, 0);
}
