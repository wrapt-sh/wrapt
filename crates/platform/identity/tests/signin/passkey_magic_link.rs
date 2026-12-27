//! Passkeys and the emailed link side by side (OS6h with OS6i): both registry kinds can be on at
//! once, and a session of every sign-in method is stored and read back. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;

use sqlx::query_scalar;
use support::magic::{Fake, enable as enable_magic};
use support::passkey::{enable_method, enabled_config, fresh_session};
use support::{MAYA, TOM, admin_cx, fixture_with, member_cx, seeds};
use wrapt_identity::{ProviderKind, SignInMethod};

const METHODS: [SignInMethod; 6] = [
    SignInMethod::Google,
    SignInMethod::Dev,
    SignInMethod::Password,
    SignInMethod::Oidc,
    SignInMethod::MagicLink,
    SignInMethod::Passkey,
];

#[tokio::test]
async fn the_passkey_and_the_magic_link_provider_are_on_together() {
    let f = fixture_with(enabled_config(), vec![]).await;
    f.identity.seed_users(&seeds()).await.unwrap();
    f.identity
        .set_magic_link_notifier(Arc::new(Fake::default()));
    enable_method(&f).await;
    enable_magic(&f).await;

    assert!(f.identity.magic_link_enabled().await.unwrap());
    assert!(f.identity.passkey_enabled().await.unwrap());
    let list = f
        .identity
        .list_auth_providers(&admin_cx(&f, MAYA, 60))
        .await
        .unwrap();
    for kind in [ProviderKind::MagicLink, ProviderKind::Passkey] {
        assert!(
            list.iter().any(|p| p.kind == kind && p.enabled),
            "{kind:?} is on: {list:?}"
        );
    }
    let slugs: Vec<_> = list
        .iter()
        .filter(|p| matches!(p.kind, ProviderKind::MagicLink | ProviderKind::Passkey))
        .map(|p| p.slug.as_str())
        .collect();
    assert!(
        slugs.contains(&"magic_link") && slugs.contains(&"passkey"),
        "{slugs:?}"
    );
}

#[tokio::test]
async fn a_session_of_every_sign_in_method_is_stored_and_listed() {
    let f = fixture_with(enabled_config(), vec![]).await;
    f.identity.seed_users(&seeds()).await.unwrap();
    let mut started = Vec::new();
    for method in METHODS {
        started.push((method, fresh_session(&f, TOM, method).await));
    }
    let listed = f
        .identity
        .sessions()
        .list_mine(&member_cx(&f, TOM), None)
        .await
        .unwrap();
    for (method, session) in &started {
        let stored: String =
            query_scalar("SELECT sign_in_method FROM identity.session WHERE id = $1")
                .bind(session.info.id)
                .fetch_one(f.test.admin())
                .await
                .unwrap();
        assert_eq!(stored, method.as_str());
        assert!(
            listed
                .iter()
                .any(|s| s.id == session.info.id && s.sign_in_method == *method),
            "{method:?} is listed: {listed:?}"
        );
    }
}
