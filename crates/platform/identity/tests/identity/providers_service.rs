//! The sign-in provider registry service (OS6b, ADR-0120 section 3): the effective list, seeding,
//! the tri-state `enabled`, create, update, enable and disable, authorization and events. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use sqlx::query_scalar;
use support::{MAYA, TOM, admin_cx, base_config, cx_with, fixture_with, member_cx, seeds};
use wrapt_authz::AuthzError;
use wrapt_config::Secret;
use wrapt_core::principal::{PrincipalKind, Role};
use wrapt_db::DbError;
use wrapt_identity::{
    AuthProvider, CredentialSource, IdentityConfig, IdentityError, IdentityEvent, NewAuthProvider,
    Preset, ProviderKind, UpdateAuthProvider,
};

fn google_config() -> IdentityConfig {
    let mut c = base_config();
    c.google.client_id = "google-client.example".to_owned();
    c.google.client_secret = Secret::new("google-secret-sentinel");
    c
}

async fn env(config: IdentityConfig) -> support::Fixture {
    let f = fixture_with(config, vec![]).await;
    f.identity.seed_users(&seeds()).await.unwrap();
    f
}

async fn rows(f: &support::Fixture) -> i64 {
    query_scalar("SELECT count(*) FROM identity.auth_provider")
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

fn find<'a>(list: &'a [AuthProvider], slug: &str) -> &'a AuthProvider {
    list.iter().find(|p| p.slug == slug).expect("a provider")
}

fn acme() -> NewAuthProvider {
    NewAuthProvider::oidc("acme", "Acme", "https://idp.example", "client-1")
}

#[tokio::test]
async fn an_empty_table_still_yields_google_from_the_configuration_and_the_password_flag() {
    let f = env(google_config()).await;
    let list = f.identity.effective_providers().await.unwrap();
    assert_eq!(rows(&f).await, 0, "reading never writes");
    let google = find(&list, "google");
    assert!(google.enabled);
    assert_eq!(google.kind, ProviderKind::Oidc);
    assert_eq!(google.preset, Some(Preset::Google));
    assert_eq!(google.credential_source, CredentialSource::Config);
    assert!(google.trusted_for_email);
    assert_eq!(google.id, None);
    assert_eq!(
        google.issuer_url.as_deref(),
        Some("https://accounts.google.com/")
    );
    assert_eq!(google.client_id.as_deref(), Some("google-client.example"));
    let password = find(&list, "password");
    assert!(!password.enabled, "the flag defaults to off");
    assert!(!f.identity.password_enabled().await.unwrap());

    let mut c = google_config();
    c.password.enabled = true;
    let f = env(c).await;
    assert!(f.identity.password_enabled().await.unwrap());
    assert!(find(&f.identity.effective_providers().await.unwrap(), "password").enabled);
}

#[tokio::test]
async fn without_a_google_configuration_there_is_no_google_provider() {
    let f = env(base_config()).await;
    let list = f.identity.effective_providers().await.unwrap();
    assert!(list.iter().all(|p| p.slug != "google"));
    assert_eq!(list.len(), 2, "the password row and the virtual email link");
    let admin = admin_cx(&f, MAYA, 60);
    let listed = f.identity.list_auth_providers(&admin).await.unwrap();
    assert!(listed.iter().all(|p| p.slug != "google"));
}

#[tokio::test]
async fn the_first_admin_list_seeds_the_rows_and_gives_them_ids() {
    let f = env(google_config()).await;
    let admin = admin_cx(&f, MAYA, 60);
    let list = f.identity.list_auth_providers(&admin).await.unwrap();
    assert_eq!(list.len(), 3, "google, password and the virtual email link");
    assert!(list.iter().all(|p| p.id.is_some()));
    assert_eq!(rows(&f).await, 2, "the email link persists nothing");
    let again = f.identity.list_auth_providers(&admin).await.unwrap();
    assert_eq!(again, list);
    assert_eq!(rows(&f).await, 2);
    // `get` seeds too, and returns the same row.
    let google = find(&list, "google");
    let got = f
        .identity
        .get_auth_provider(&admin, google.id.unwrap())
        .await
        .unwrap();
    assert_eq!(&got, google);
    // The seeded rows follow the configuration: the stored `enabled` is null.
    let enabled: Vec<Option<bool>> =
        query_scalar("SELECT enabled FROM identity.auth_provider ORDER BY slug")
            .fetch_all(f.test.admin())
            .await
            .unwrap();
    assert_eq!(enabled, [None, None]);
}

#[tokio::test]
async fn seeding_is_concurrent_safe() {
    let f = env(google_config()).await;
    let admin = admin_cx(&f, MAYA, 60);
    let mut tasks = Vec::new();
    for _ in 0..6 {
        let identity = f.identity.clone();
        let cx = admin.clone();
        tasks.push(tokio::spawn(async move {
            identity.list_auth_providers(&cx).await.unwrap()
        }));
    }
    for t in tasks {
        assert_eq!(t.await.unwrap().len(), 3);
    }
    assert_eq!(rows(&f).await, 2);
}

#[tokio::test]
async fn an_explicit_enabled_beats_the_configuration_and_null_follows_it() {
    let f = env(google_config()).await;
    let admin = admin_cx(&f, MAYA, 60);
    let list = f.identity.list_auth_providers(&admin).await.unwrap();
    let google = find(&list, "google").id.unwrap();
    let password = find(&list, "password").id.unwrap();

    // Password first: turning Google off must leave a way in.
    f.identity
        .set_auth_provider_enabled(&admin, password, true, None)
        .await
        .unwrap();
    f.identity
        .set_auth_provider_enabled(&admin, google, false, None)
        .await
        .unwrap();
    let eff = f.identity.effective_providers().await.unwrap();
    assert!(
        !find(&eff, "google").enabled,
        "explicit off beats the configuration"
    );
    assert!(find(&eff, "password").enabled, "explicit on beats the flag");
    assert!(f.identity.password_enabled().await.unwrap());
    let shown = f.identity.get_auth_provider(&admin, google).await.unwrap();
    assert_eq!(shown.enabled_explicit, Some(false));

    // A second instance with the Google configuration removed: the explicit `true` on a
    // configuration-sourced row cannot make it work without credentials.
    f.identity
        .set_auth_provider_enabled(&admin, google, true, None)
        .await
        .unwrap();
    let (bare, _) = support::another(&f, base_config());
    let eff = bare.effective_providers().await.unwrap();
    assert!(!find(&eff, "google").enabled, "no credentials, no sign-in");
}

#[tokio::test]
async fn an_unset_row_follows_the_configuration_of_each_process() {
    let f = env(google_config()).await;
    let admin = admin_cx(&f, MAYA, 60);
    f.identity.list_auth_providers(&admin).await.unwrap();
    // Same database, another process whose configuration turns the password on.
    let mut c = google_config();
    c.password.enabled = true;
    let (other, _) = support::another(&f, c);
    assert!(other.password_enabled().await.unwrap());
    assert!(!f.identity.password_enabled().await.unwrap());
}

#[tokio::test]
async fn changes_need_an_admin_and_a_fresh_sign_in_and_a_member_sees_nothing() {
    let f = env(google_config()).await;
    let admin = admin_cx(&f, MAYA, 60);
    let created = f
        .identity
        .create_auth_provider(&admin, acme())
        .await
        .unwrap();
    let id = created.id.unwrap();

    let stale = admin_cx(&f, MAYA, 3_600);
    let pat = cx_with(&f, MAYA, Role::Admin, PrincipalKind::Pat, Some(60));
    for cx in [&stale, &pat] {
        assert!(matches!(
            f.identity
                .create_auth_provider(
                    cx,
                    NewAuthProvider::oidc("b", "B", "https://b.example", "c")
                )
                .await,
            Err(IdentityError::Authz(AuthzError::StepUpRequired))
        ));
        assert!(matches!(
            f.identity
                .update_auth_provider(cx, id, UpdateAuthProvider::default(), None)
                .await,
            Err(IdentityError::Authz(AuthzError::StepUpRequired))
        ));
        assert!(matches!(
            f.identity
                .set_auth_provider_enabled(cx, id, true, None)
                .await,
            Err(IdentityError::Authz(AuthzError::StepUpRequired))
        ));
        assert!(matches!(
            f.identity
                .set_auth_provider_secret(cx, id, Secret::new("s"), None)
                .await,
            Err(IdentityError::Authz(AuthzError::StepUpRequired))
        ));
    }
    // Reading needs an admin, not a fresh sign-in.
    assert!(f.identity.list_auth_providers(&stale).await.is_ok());

    let member = member_cx(&f, TOM);
    assert!(matches!(
        f.identity.list_auth_providers(&member).await,
        Err(IdentityError::NotFound)
    ));
    assert!(matches!(
        f.identity.get_auth_provider(&member, id).await,
        Err(IdentityError::NotFound)
    ));
    assert!(matches!(
        f.identity.create_auth_provider(&member, acme()).await,
        Err(IdentityError::NotFound)
    ));
    assert!(matches!(
        f.identity
            .set_auth_provider_enabled(&member, id, true, None)
            .await,
        Err(IdentityError::NotFound)
    ));
}

#[tokio::test]
async fn create_stores_a_disabled_database_provider_and_update_changes_what_may_change() {
    let f = env(google_config()).await;
    let admin = admin_cx(&f, MAYA, 60);
    let created = f
        .identity
        .create_auth_provider(&admin, acme())
        .await
        .unwrap();
    assert_eq!(created.slug, "acme");
    assert_eq!(created.kind, ProviderKind::Oidc);
    assert_eq!(created.credential_source, CredentialSource::Database);
    assert!(
        !created.enabled,
        "a new provider is off until an admin enables it"
    );
    assert!(!created.trusted_for_email);
    assert!(!created.has_secret);
    assert_eq!(created.revision, 1);
    assert_eq!(created.scopes, ["openid", "email", "profile"]);
    let id = created.id.unwrap();

    let update = UpdateAuthProvider {
        display_name: Some("Acme SSO".to_owned()),
        client_id: Some("client-2".to_owned()),
        scopes: Some(vec!["openid".to_owned(), "email".to_owned()]),
        trusted_for_email: Some(true),
        display_order: Some(5),
        ..UpdateAuthProvider::default()
    };
    let updated = f
        .identity
        .update_auth_provider(&admin, id, update, None)
        .await
        .unwrap();
    assert_eq!(updated.display_name, "Acme SSO");
    assert_eq!(updated.client_id.as_deref(), Some("client-2"));
    assert_eq!(updated.scopes, ["openid", "email"]);
    assert!(updated.trusted_for_email);
    assert_eq!(updated.display_order, 5);
    assert_eq!(updated.revision, 2);

    f.identity
        .set_auth_provider_enabled(&admin, id, true, None)
        .await
        .unwrap();
    let eff = f.identity.effective_providers().await.unwrap();
    assert!(find(&eff, "acme").enabled);
    assert_eq!(find(&eff, "acme").revision, 3);
}

#[tokio::test]
async fn the_issuer_cannot_change_after_creation() {
    let f = env(base_config()).await;
    let admin = admin_cx(&f, MAYA, 60);
    let id = f
        .identity
        .create_auth_provider(&admin, acme())
        .await
        .unwrap()
        .id
        .unwrap();
    let change = UpdateAuthProvider {
        issuer_url: Some("https://other.example".to_owned()),
        ..UpdateAuthProvider::default()
    };
    let e = f
        .identity
        .update_auth_provider(&admin, id, change, None)
        .await
        .unwrap_err();
    assert!(
        matches!(e, IdentityError::Conflict("issuer_immutable")),
        "{e:?}"
    );
    // Naming the same issuer is not a change.
    let same = UpdateAuthProvider {
        issuer_url: Some("https://idp.example".to_owned()),
        display_name: Some("Same".to_owned()),
        ..UpdateAuthProvider::default()
    };
    assert!(
        f.identity
            .update_auth_provider(&admin, id, same, None)
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn a_configuration_sourced_row_refuses_issuer_client_scopes_and_secret_edits() {
    let f = env(google_config()).await;
    let admin = admin_cx(&f, MAYA, 60);
    let list = f.identity.list_auth_providers(&admin).await.unwrap();
    let google = find(&list, "google").id.unwrap();
    for update in [
        UpdateAuthProvider {
            issuer_url: Some("https://idp.example".to_owned()),
            ..UpdateAuthProvider::default()
        },
        UpdateAuthProvider {
            client_id: Some("other".to_owned()),
            ..UpdateAuthProvider::default()
        },
        UpdateAuthProvider {
            scopes: Some(vec!["openid".to_owned()]),
            ..UpdateAuthProvider::default()
        },
    ] {
        let e = f
            .identity
            .update_auth_provider(&admin, google, update, None)
            .await
            .unwrap_err();
        assert!(
            matches!(e, IdentityError::Conflict("managed_by_configuration")),
            "{e:?}"
        );
    }
    let e = f
        .identity
        .set_auth_provider_secret(&admin, google, Secret::new("x"), None)
        .await
        .unwrap_err();
    assert!(
        matches!(e, IdentityError::Conflict("managed_by_configuration")),
        "{e:?}"
    );
    // The four things an admin may tune.
    let tune = UpdateAuthProvider {
        display_name: Some("Sign in with Google".to_owned()),
        trusted_for_email: Some(false),
        display_order: Some(1),
        ..UpdateAuthProvider::default()
    };
    let g = f
        .identity
        .update_auth_provider(&admin, google, tune, None)
        .await
        .unwrap();
    assert_eq!(g.display_name, "Sign in with Google");
    assert!(!g.trusted_for_email);
    // Credentials still come from the configuration, never from the table.
    let stored: Option<String> =
        query_scalar("SELECT client_id FROM identity.auth_provider WHERE slug = 'google'")
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(stored, None);
}

#[tokio::test]
async fn a_password_row_takes_no_issuer_or_client() {
    let f = env(base_config()).await;
    let admin = admin_cx(&f, MAYA, 60);
    let list = f.identity.list_auth_providers(&admin).await.unwrap();
    let password = find(&list, "password").id.unwrap();
    let e = f
        .identity
        .update_auth_provider(
            &admin,
            password,
            UpdateAuthProvider {
                client_id: Some("x".to_owned()),
                ..UpdateAuthProvider::default()
            },
            None,
        )
        .await
        .unwrap_err();
    assert!(
        matches!(e, IdentityError::Invalid(_) | IdentityError::Conflict(_)),
        "{e:?}"
    );
    let e = f
        .identity
        .set_auth_provider_secret(&admin, password, Secret::new("x"), None)
        .await
        .unwrap_err();
    assert!(
        matches!(e, IdentityError::Invalid(_) | IdentityError::Conflict(_)),
        "{e:?}"
    );
}

#[tokio::test]
async fn issuer_urls_are_validated() {
    let f = env(base_config()).await;
    let admin = admin_cx(&f, MAYA, 60);
    for bad in [
        "http://idp.example",
        "ftp://idp.example",
        "https://user:pw@idp.example",
        "https://idp.example/?x=1",
        "https://idp.example/#frag",
        "https://",
        "idp.example",
        "",
        "https://127.0.0.1.example.com@evil.example",
    ] {
        let e = f
            .identity
            .create_auth_provider(&admin, NewAuthProvider::oidc("bad", "Bad", bad, "c"))
            .await
            .unwrap_err();
        assert!(matches!(e, IdentityError::Invalid(_)), "{bad}: {e:?}");
    }
    for good in [
        "https://idp.example",
        "https://idp.example/realms/main",
        "http://127.0.0.1:9000",
        "http://localhost:9000/",
        "http://[::1]:9000",
    ] {
        let slug = format!("p{}", rows(&f).await);
        f.identity
            .create_auth_provider(&admin, NewAuthProvider::oidc(&slug, "Ok", good, "c"))
            .await
            .unwrap_or_else(|e| panic!("{good}: {e:?}"));
    }
}

#[tokio::test]
async fn slugs_are_validated_and_reserved_slugs_belong_to_their_presets() {
    let f = env(base_config()).await;
    let admin = admin_cx(&f, MAYA, 60);
    for bad in [
        "",
        "A",
        "a b",
        "-a",
        "a-",
        "a_b",
        &"x".repeat(41),
        "google",
        "password",
        "passkey",
    ] {
        let e = f
            .identity
            .create_auth_provider(
                &admin,
                NewAuthProvider::oidc(bad, "N", "https://idp.example", "c"),
            )
            .await
            .unwrap_err();
        assert!(matches!(e, IdentityError::Invalid(_)), "{bad}: {e:?}");
    }
    f.identity
        .create_auth_provider(&admin, acme())
        .await
        .unwrap();
    let e = f
        .identity
        .create_auth_provider(&admin, acme())
        .await
        .unwrap_err();
    assert!(matches!(e, IdentityError::Conflict(_)), "{e:?}");
    // A second password row is refused, whatever the slug says.
    let mut pw = NewAuthProvider::oidc("password", "Pw", "https://idp.example", "c");
    pw.kind = ProviderKind::Password;
    pw.issuer_url = None;
    pw.client_id = None;
    f.identity.list_auth_providers(&admin).await.unwrap();
    assert!(matches!(
        f.identity
            .create_auth_provider(&admin, pw)
            .await
            .unwrap_err(),
        IdentityError::Conflict(_)
    ));
}

#[tokio::test]
async fn at_most_one_google_preset_row() {
    // The configured Google row exists after the first listing: a second preset is a conflict.
    let f = env(google_config()).await;
    let admin = admin_cx(&f, MAYA, 60);
    let mut g = NewAuthProvider::oidc("google", "Google 2", "https://accounts.google.com", "c");
    g.preset = Some(Preset::Google);
    let e = f
        .identity
        .create_auth_provider(&admin, g)
        .await
        .unwrap_err();
    assert!(matches!(e, IdentityError::Conflict(_)), "{e:?}");
    // Without a configured Google an admin may create the preset by hand, trusted by default.
    let f = env(base_config()).await;
    let admin = admin_cx(&f, MAYA, 60);
    let mut g = NewAuthProvider::oidc("google", "Google", "https://accounts.google.com", "c");
    g.preset = Some(Preset::Google);
    let created = f.identity.create_auth_provider(&admin, g).await.unwrap();
    assert!(created.trusted_for_email);
    assert_eq!(created.credential_source, CredentialSource::Database);
    let mut again = NewAuthProvider::oidc("google", "Google", "https://accounts.google.com", "c");
    again.preset = Some(Preset::Google);
    assert!(matches!(
        f.identity
            .create_auth_provider(&admin, again)
            .await
            .unwrap_err(),
        IdentityError::Conflict(_)
    ));
}

#[tokio::test]
async fn a_stale_revision_is_a_version_conflict_and_a_match_bumps_it() {
    let f = env(base_config()).await;
    let admin = admin_cx(&f, MAYA, 60);
    let created = f
        .identity
        .create_auth_provider(&admin, acme())
        .await
        .unwrap();
    let id = created.id.unwrap();
    let rename = |n: &str| UpdateAuthProvider {
        display_name: Some(n.to_owned()),
        ..UpdateAuthProvider::default()
    };
    let v1 = wrapt_core::Version::try_from(1).unwrap();
    let v2 = f
        .identity
        .update_auth_provider(&admin, id, rename("One"), Some(v1))
        .await
        .unwrap();
    assert_eq!(v2.revision, 2);
    let e = f
        .identity
        .update_auth_provider(&admin, id, rename("Two"), Some(v1))
        .await
        .unwrap_err();
    assert!(
        matches!(e, IdentityError::Db(DbError::VersionConflict(_))),
        "{e:?}"
    );
    let shown = f.identity.get_auth_provider(&admin, id).await.unwrap();
    assert_eq!(shown.display_name, "One");
}

#[tokio::test]
async fn an_unknown_provider_is_not_found() {
    let f = env(base_config()).await;
    let admin = admin_cx(&f, MAYA, 60);
    let id = uuid::Uuid::now_v7();
    assert!(matches!(
        f.identity.get_auth_provider(&admin, id).await,
        Err(IdentityError::NotFound)
    ));
    assert!(matches!(
        f.identity
            .set_auth_provider_enabled(&admin, id, true, None)
            .await,
        Err(IdentityError::NotFound)
    ));
    assert!(matches!(
        f.identity
            .update_auth_provider(&admin, id, UpdateAuthProvider::default(), None)
            .await,
        Err(IdentityError::NotFound)
    ));
}

#[tokio::test]
async fn every_change_records_an_event_with_ids_and_field_names_only() {
    let f = env(google_config()).await;
    let admin = admin_cx(&f, MAYA, 60);
    f.sink.take();
    let created = f
        .identity
        .create_auth_provider(&admin, acme())
        .await
        .unwrap();
    let id = created.id.unwrap();
    f.identity
        .update_auth_provider(
            &admin,
            id,
            UpdateAuthProvider {
                display_name: Some("Acme SSO".to_owned()),
                trusted_for_email: Some(true),
                ..UpdateAuthProvider::default()
            },
            None,
        )
        .await
        .unwrap();
    f.identity
        .set_auth_provider_enabled(&admin, id, true, None)
        .await
        .unwrap();
    f.identity
        .set_auth_provider_enabled(&admin, id, false, None)
        .await
        .unwrap();
    // Seeding is not an event.
    let events: Vec<IdentityEvent> = f
        .sink
        .take()
        .into_iter()
        .filter(|e| {
            matches!(
                e,
                IdentityEvent::AuthProviderCreated { .. }
                    | IdentityEvent::AuthProviderUpdated { .. }
                    | IdentityEvent::AuthProviderEnabled { .. }
                    | IdentityEvent::AuthProviderDisabled { .. }
            )
        })
        .collect();
    assert_eq!(events.len(), 4, "{events:?}");
    assert!(matches!(
        &events[0],
        IdentityEvent::AuthProviderCreated { provider_id, slug, kind, by }
            if *provider_id == id && slug == "acme" && *kind == "oidc" && *by == MAYA
    ));
    assert!(matches!(
        &events[1],
        IdentityEvent::AuthProviderUpdated { provider_id, slug, changed, by }
            if *provider_id == id && slug == "acme" && *by == MAYA
                && changed == &["display_name", "trusted_for_email"]
    ));
    assert!(
        matches!(&events[2], IdentityEvent::AuthProviderEnabled { slug, .. } if slug == "acme")
    );
    assert!(
        matches!(&events[3], IdentityEvent::AuthProviderDisabled { slug, .. } if slug == "acme")
    );
    let text = format!("{events:?}");
    assert!(
        !text.contains("Acme SSO") && !text.contains("client-1") && !text.contains("idp.example")
    );
}

#[tokio::test]
async fn a_no_op_update_changes_nothing_and_records_nothing() {
    let f = env(base_config()).await;
    let admin = admin_cx(&f, MAYA, 60);
    let created = f
        .identity
        .create_auth_provider(&admin, acme())
        .await
        .unwrap();
    f.sink.take();
    let same = f
        .identity
        .update_auth_provider(
            &admin,
            created.id.unwrap(),
            UpdateAuthProvider::default(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(same.revision, 1);
    assert!(f.sink.take().is_empty());
}
