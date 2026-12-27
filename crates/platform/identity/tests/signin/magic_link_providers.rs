//! The magic-link entry of the provider registry (OS6i, ADR-0120 section 3): a virtual disabled
//! entry that persists nothing until an administrator enables it, enable with and without mail,
//! disable that deletes the row and revokes the method's sessions, and the rollback guarantee that
//! the previous binary can read every row afterwards. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;

use sqlx::query_scalar;
use support::magic::{BROWSER_A, Fake, enable, magic_env, token_of};
use support::{Fixture, MAYA, TOM, admin_cx, another, base_config, fixture_with, seeds};
use wrapt_identity::password::SessionRequest;
use wrapt_identity::{
    AuthProvider, IdentityError, MagicLinkFailure, NewAuthProvider, ProviderKind,
    UpdateAuthProvider,
};

async fn rows(f: &Fixture, sql: &'static str) -> i64 {
    query_scalar(sql).fetch_one(f.test.admin()).await.unwrap()
}

fn magic(list: &[AuthProvider]) -> &AuthProvider {
    list.iter()
        .find(|p| p.kind == ProviderKind::MagicLink)
        .expect("the magic-link entry")
}

async fn plain_env() -> Fixture {
    let f = fixture_with(base_config(), vec![]).await;
    f.identity.seed_users(&seeds()).await.unwrap();
    f
}

/// What the previous binary's provider reader does: every row decodes to a kind it knows.
async fn previous_reader_decodes_every_row(f: &Fixture) {
    let unknown = rows(
        f,
        "SELECT count(*) FROM identity.auth_provider WHERE kind NOT IN ('password', 'oidc')",
    )
    .await;
    assert_eq!(unknown, 0, "a kind the previous binary cannot decode");
    let sessions = rows(
        f,
        "SELECT count(*) FROM identity.session \
         WHERE sign_in_method NOT IN ('google', 'dev', 'password', 'oidc') AND revoked_at IS NULL",
    )
    .await;
    assert_eq!(
        sessions, 0,
        "a live session the previous binary cannot decode"
    );
}

#[tokio::test]
async fn the_admin_list_shows_a_virtual_disabled_entry_and_persists_nothing() {
    let f = plain_env().await;
    let admin = admin_cx(&f, MAYA, 60);
    let list = f.identity.list_auth_providers(&admin).await.unwrap();
    let entry = magic(&list);
    assert_eq!(entry.slug, "magic_link");
    assert_eq!(entry.display_name, "Email link");
    assert!(!entry.enabled);
    assert!(
        entry.id.is_some(),
        "a fixed id so enable and disable stay uniform"
    );
    assert!(entry.issuer_url.is_none() && entry.client_id.is_none() && !entry.has_secret);
    assert_eq!(
        rows(
            &f,
            "SELECT count(*) FROM identity.auth_provider WHERE kind = 'magic_link'"
        )
        .await,
        0,
        "listing never persists the entry"
    );
    previous_reader_decodes_every_row(&f).await;
    let again = f.identity.list_auth_providers(&admin).await.unwrap();
    assert_eq!(magic(&again).id, entry.id, "the id is stable");
    // The effective list carries it too, disabled.
    let effective = f.identity.effective_providers().await.unwrap();
    assert!(!magic(&effective).enabled);
    assert!(!f.identity.magic_link_enabled().await.unwrap());
}

#[tokio::test]
async fn enabling_without_mail_is_409_mail_unavailable() {
    let f = plain_env().await;
    let admin = admin_cx(&f, MAYA, 60);
    let id = magic(&f.identity.list_auth_providers(&admin).await.unwrap())
        .id
        .unwrap();
    let r = f
        .identity
        .set_auth_provider_enabled(&admin, id, true, None)
        .await;
    assert!(
        matches!(r, Err(IdentityError::Conflict("mail_unavailable"))),
        "{r:?}"
    );
    assert_eq!(
        rows(
            &f,
            "SELECT count(*) FROM identity.auth_provider WHERE kind = 'magic_link'"
        )
        .await,
        0
    );
    // Disabling always works, even when nothing is enabled.
    let off = f
        .identity
        .set_auth_provider_enabled(&admin, id, false, None)
        .await
        .unwrap();
    assert!(!off.enabled);
}

#[tokio::test]
async fn enabling_with_mail_inserts_the_one_row_and_the_method_is_effective() {
    let f = plain_env().await;
    f.identity
        .set_magic_link_notifier(Arc::new(Fake::default()));
    enable(&f).await;
    enable(&f).await; // idempotent
    assert_eq!(
        rows(
            &f,
            "SELECT count(*) FROM identity.auth_provider WHERE kind = 'magic_link'"
        )
        .await,
        1
    );
    let admin = admin_cx(&f, MAYA, 60);
    let list = f.identity.list_auth_providers(&admin).await.unwrap();
    assert!(magic(&list).enabled);
    assert!(f.identity.magic_link_enabled().await.unwrap());
    let got = f
        .identity
        .get_auth_provider(&admin, magic(&list).id.unwrap())
        .await
        .unwrap();
    assert!(got.enabled && got.kind == ProviderKind::MagicLink);
}

#[tokio::test]
async fn the_effective_enabled_needs_a_notifier_even_with_the_row() {
    let (f, _router, _fake) = magic_env().await;
    // A node whose mail configuration is off: same database, no notifier.
    let (other, _sink) = another(&f, base_config());
    let list = other.effective_providers().await.unwrap();
    assert!(!magic(&list).enabled, "the method vanishes with mail");
    assert!(!other.magic_link_enabled().await.unwrap());
    assert!(f.identity.magic_link_enabled().await.unwrap());
}

#[tokio::test]
async fn disabling_deletes_the_row_and_revokes_the_sessions_of_the_method() {
    let (f, _router, fake) = magic_env().await;
    support::magic::keep_a_way_in(&f).await;
    let ml = f.identity.magic_links();
    ml.request("tom@wrapt.example", None, BROWSER_A, None)
        .await
        .unwrap();
    ml.request("tom@wrapt.example", None, BROWSER_A, None)
        .await
        .unwrap();
    let links = fake.links(2).await;
    let signed = ml
        .confirm(
            &token_of(&links[0].2),
            Some(BROWSER_A),
            &SessionRequest::default(),
        )
        .await
        .unwrap();
    let dev = support::sign_in(&f, TOM).await; // another method's session survives
    let admin = admin_cx(&f, MAYA, 60);
    let id = magic(&f.identity.list_auth_providers(&admin).await.unwrap())
        .id
        .unwrap();
    let off = f
        .identity
        .set_auth_provider_enabled(&admin, id, false, None)
        .await
        .unwrap();
    assert!(!off.enabled);
    assert_eq!(
        rows(
            &f,
            "SELECT count(*) FROM identity.auth_provider WHERE kind = 'magic_link'"
        )
        .await,
        0
    );
    let revoked: bool =
        query_scalar("SELECT revoked_at IS NOT NULL FROM identity.session WHERE id = $1")
            .bind(signed.session.info.id)
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert!(revoked, "the magic-link session is revoked");
    let kept: bool = query_scalar("SELECT revoked_at IS NULL FROM identity.session WHERE id = $1")
        .bind(dev.info.id)
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert!(kept, "other methods' sessions stay");
    previous_reader_decodes_every_row(&f).await;
    // A link already issued is unusable, and the routes are gone.
    let r = ml
        .confirm(
            &token_of(&links[1].2),
            Some(BROWSER_A),
            &SessionRequest::default(),
        )
        .await;
    assert!(matches!(r, Err(MagicLinkFailure::Unavailable)), "{r:?}");
    // Enable then disable again leaves the same clean state.
    enable(&f).await;
    let id = magic(&f.identity.list_auth_providers(&admin).await.unwrap())
        .id
        .unwrap();
    f.identity
        .set_auth_provider_enabled(&admin, id, false, None)
        .await
        .unwrap();
    previous_reader_decodes_every_row(&f).await;
}

#[tokio::test]
async fn the_kind_cannot_be_created_and_its_credential_fields_cannot_change() {
    let (f, _router, _fake) = magic_env().await;
    let admin = admin_cx(&f, MAYA, 60);
    let created = f
        .identity
        .create_auth_provider(
            &admin,
            NewAuthProvider {
                slug: "magic_link".to_owned(),
                kind: ProviderKind::MagicLink,
                preset: None,
                display_name: "Email link".to_owned(),
                issuer_url: None,
                client_id: None,
                scopes: None,
                trusted_for_email: None,
                display_order: None,
            },
        )
        .await;
    assert!(
        matches!(created, Err(IdentityError::Invalid(_))),
        "{created:?}"
    );
    let id = magic(&f.identity.list_auth_providers(&admin).await.unwrap())
        .id
        .unwrap();
    for update in [
        UpdateAuthProvider {
            client_id: Some("client".to_owned()),
            ..UpdateAuthProvider::default()
        },
        UpdateAuthProvider {
            issuer_url: Some("https://idp.example".to_owned()),
            ..UpdateAuthProvider::default()
        },
        UpdateAuthProvider {
            scopes: Some(vec!["openid".to_owned()]),
            ..UpdateAuthProvider::default()
        },
    ] {
        let r = f
            .identity
            .update_auth_provider(&admin, id, update, None)
            .await;
        assert!(matches!(r, Err(IdentityError::Invalid(_))), "{r:?}");
    }
}

#[tokio::test]
async fn an_oidc_provider_called_magic_dash_link_coexists_and_the_underscore_slug_is_refused() {
    let (f, _router, _fake) = magic_env().await;
    let admin = admin_cx(&f, MAYA, 60);
    let dashed = f
        .identity
        .create_auth_provider(
            &admin,
            NewAuthProvider::oidc("magic-link", "Magic", "https://idp.example", "client-1"),
        )
        .await
        .unwrap();
    assert_eq!(dashed.slug, "magic-link");
    let list = f.identity.list_auth_providers(&admin).await.unwrap();
    assert!(
        list.iter()
            .any(|p| p.slug == "magic-link" && p.kind == ProviderKind::Oidc)
    );
    assert!(magic(&list).enabled, "the managed row is untouched");
    let underscored = f
        .identity
        .create_auth_provider(
            &admin,
            NewAuthProvider::oidc("magic_link", "Magic", "https://idp.example", "client-2"),
        )
        .await;
    assert!(
        matches!(underscored, Err(IdentityError::Invalid(_))),
        "{underscored:?}"
    );
}
