//! Linking a provider identity to a signed-in person (OS6g-2, ADR-0120 section 3): a CSRF-safe
//! start by an API call that needs a fresh sign-in, a one-time link intent in `identity.link_login`
//! (never in `oidc_login`), the shared callback that re-checks the authorizing session, links
//! without provisioning and without a new session, refuses a subject of another person, and
//! the privacy handling of the pending intent. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use http::StatusCode;
use sqlx::{query, query_scalar};
use support::fake_issuer::FakeIssuer;
use support::generic::{Multi, multi, multi_with, sign_in, urlencode};
use support::password::{PASSWORD, store_password};
use support::web::{get, query_param, send};
use support::{cookie_pair, cx_with};
use url::Url;
use uuid::Uuid;
use wrapt_authz::AuthzError;
use wrapt_core::Clock as _;
use wrapt_core::id::UserId;
use wrapt_core::principal::{PrincipalKind, Role};
use wrapt_core::time::Timestamp;
use wrapt_identity::{IdentityError, IdentityEvent, NewSession, SignInMethod, StartSession};

const TOM_EMAIL: &str = "tom@wrapt.example";

fn ago(m: &Multi, secs: i64) -> Timestamp {
    Timestamp::from_jiff(
        m.f.clock
            .now()
            .as_jiff()
            .checked_sub(jiff::SignedDuration::from_secs(secs))
            .unwrap(),
    )
}

/// A browser session of `user` that authenticated `age` seconds ago.
async fn session(m: &Multi, user: UserId, age: i64) -> NewSession {
    m.f.identity
        .start_session(StartSession {
            auth_time: Some(ago(m, age)),
            ..StartSession::new(user, SignInMethod::Dev)
        })
        .await
        .unwrap()
}

fn cx(m: &Multi, user: UserId, age: i64) -> wrapt_core::Ctx {
    cx_with(&m.f, user, Role::Member, PrincipalKind::Session, Some(age))
}

struct Started {
    authorize: Url,
    state: String,
    /// The binding cookie and the authorizing session's cookie, as the browser sends them.
    cookie: String,
}

/// `POST /me/sign-in-methods/{slug}:link` as the service sees it.
async fn start(m: &Multi, user: UserId, s: &NewSession, slug: &str) -> Started {
    let started =
        m.f.identity
            .sign_in_methods()
            .start_link(&cx(m, user, 60), s.info.id, slug)
            .await
            .unwrap();
    let authorize = Url::parse(&started.start_url).unwrap();
    let state = query_param(&started.start_url, "state").unwrap();
    let cookie = format!(
        "{}; {}",
        cookie_pair(&started.set_cookie),
        cookie_pair(&s.set_cookie)
    );
    Started {
        authorize,
        state,
        cookie,
    }
}

async fn finish(
    m: &Multi,
    path: &str,
    issuer: &FakeIssuer,
    started: &Started,
) -> support::web::Resp {
    let code = issuer.approve(&started.authorize);
    let uri = format!(
        "{path}?code={}&state={}",
        urlencode(&code),
        urlencode(&started.state)
    );
    send(&m.router, get(&uri, Some(&started.cookie))).await
}

async fn identities(m: &Multi) -> Vec<(Uuid, String)> {
    sqlx::query_as("SELECT user_id, subject FROM identity.user_identity ORDER BY subject")
        .fetch_all(m.f.test.admin())
        .await
        .unwrap()
}

async fn count(m: &Multi, table: &str) -> i64 {
    let sql = match table {
        "link_login" => "SELECT count(*) FROM identity.link_login",
        "oidc_login" => "SELECT count(*) FROM identity.oidc_login",
        "session" => "SELECT count(*) FROM identity.session",
        _ => panic!("add {table}"),
    };
    query_scalar(sql).fetch_one(m.f.test.admin()).await.unwrap()
}

// (c)
#[tokio::test]
async fn the_start_needs_a_fresh_sign_in_a_known_enabled_provider_and_stores_a_link_intent() {
    let m = multi(false).await;
    m.provider("acme", &m.a, true).await;
    let s = session(&m, support::TOM, 60).await;
    let service = m.f.identity.sign_in_methods();

    let r = service
        .start_link(&cx(&m, support::TOM, 3_600), s.info.id, "acme")
        .await;
    assert!(
        matches!(r, Err(IdentityError::Authz(AuthzError::StepUpRequired))),
        "{r:?}"
    );
    let r = service
        .start_link(&cx(&m, support::TOM, 60), s.info.id, "nobody")
        .await;
    assert!(matches!(r, Err(IdentityError::NotFound)), "{r:?}");
    let r = service
        .start_link(&cx(&m, support::TOM, 60), s.info.id, "password")
        .await;
    assert!(matches!(r, Err(IdentityError::NotFound)), "{r:?}");
    assert_eq!(count(&m, "link_login").await, 0, "refusals store nothing");

    let started = start(&m, support::TOM, &s, "acme").await;
    assert!(
        started
            .authorize
            .as_str()
            .starts_with(&format!("{}/authorize", m.a.issuer())),
        "{}",
        started.authorize
    );
    assert_eq!(
        query_param(started.authorize.as_str(), "redirect_uri").as_deref(),
        Some("http://localhost:5173/auth/oidc/acme/callback"),
        "the callback is the provider's own"
    );
    // The intent is bound to the session and the person, and is not an `oidc_login` state.
    let row: (Uuid, Uuid, Option<Uuid>) =
        sqlx::query_as("SELECT session_id, user_id, provider_id FROM identity.link_login")
            .fetch_one(m.f.test.admin())
            .await
            .unwrap();
    assert_eq!(row.0, s.info.id);
    assert_eq!(row.1, support::TOM.as_uuid());
    assert!(row.2.is_some());
    assert_eq!(count(&m, "oidc_login").await, 0);
    // The browser gets the one-time binding cookie.
    assert!(
        service
            .start_link(&cx(&m, support::TOM, 60), s.info.id, "acme")
            .await
            .unwrap()
            .set_cookie
            .starts_with("wrapt_oidc=")
    );
}

#[tokio::test]
async fn a_token_or_a_provider_already_linked_cannot_start_a_link() {
    let m = multi(false).await;
    let acme = m.provider("acme", &m.a, true).await;
    let s = session(&m, support::TOM, 60).await;
    let pat = cx_with(
        &m.f,
        support::TOM,
        Role::Member,
        PrincipalKind::Pat,
        Some(60),
    );
    let r =
        m.f.identity
            .sign_in_methods()
            .start_link(&pat, s.info.id, "acme")
            .await;
    assert!(matches!(r, Err(IdentityError::Forbidden(_))), "{r:?}");

    query(
        "INSERT INTO identity.user_identity (provider_id, subject, user_id, created_at)
         VALUES ($1, 'tom-sub', $2, now())",
    )
    .bind(acme)
    .bind(support::TOM.as_uuid())
    .execute(m.f.test.admin())
    .await
    .unwrap();
    let r =
        m.f.identity
            .sign_in_methods()
            .start_link(&cx(&m, support::TOM, 60), s.info.id, "acme")
            .await;
    assert!(
        matches!(r, Err(IdentityError::Conflict("already_linked"))),
        "{r:?}"
    );
}

// (d)
#[tokio::test]
async fn the_callback_links_the_subject_starts_no_session_and_needs_no_matching_email() {
    let m = multi(false).await;
    let acme = m.provider("acme", &m.a, true).await;
    // The provider reports an address that is not Tom's: linking does not need it to match.
    m.a.update(|s| {
        s.sub = "tom-at-acme".to_owned();
        s.email = "tom.private@elsewhere.example".to_owned();
    });
    let s = session(&m, support::TOM, 60).await;
    let sessions_before = count(&m, "session").await;
    let started = start(&m, support::TOM, &s, "acme").await;
    m.f.sink.take();

    let r = finish(&m, "/auth/oidc/acme/callback", &m.a, &started).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{r:?}");
    assert_eq!(r.location(), "/settings/account?linked=1");
    assert!(
        r.set_cookie("wrapt_session").is_none(),
        "no new session: {r:?}"
    );
    assert!(
        r.set_cookie("wrapt_oidc")
            .is_some_and(|c| c.starts_with("wrapt_oidc=;")),
        "the binding cookie is spent"
    );
    assert_eq!(count(&m, "session").await, sessions_before);
    assert_eq!(count(&m, "link_login").await, 0, "the intent is spent");
    assert_eq!(
        identities(&m).await,
        [(support::TOM.as_uuid(), "tom-at-acme".to_owned())]
    );
    let linked_to: Uuid = query_scalar("SELECT provider_id FROM identity.user_identity")
        .fetch_one(m.f.test.admin())
        .await
        .unwrap();
    assert_eq!(linked_to, acme);
    let events = m.f.sink.take();
    assert!(
        events.iter().any(|e| matches!(
            e,
            IdentityEvent::SignInMethodLinked { user_id, provider }
                if *user_id == support::TOM && provider == "acme"
        )),
        "{events:?}"
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, IdentityEvent::UserProvisioned { .. })),
        "no provisioning"
    );
    let users: i64 = query_scalar(
        "SELECT count(*) FROM identity.\"user\" WHERE email = 'tom.private@elsewhere.example'",
    )
    .fetch_one(m.f.test.admin())
    .await
    .unwrap();
    assert_eq!(users, 0);
}

#[tokio::test]
async fn a_subject_linked_to_another_person_is_refused_and_nothing_changes() {
    let m = multi(false).await;
    let acme = m.provider("acme", &m.a, true).await;
    let ada = m.member("ada@wrapt.example", Role::Member).await;
    query(
        "INSERT INTO identity.user_identity (provider_id, subject, user_id, created_at)
         VALUES ($1, 'shared-sub', $2, now())",
    )
    .bind(acme)
    .bind(ada.as_uuid())
    .execute(m.f.test.admin())
    .await
    .unwrap();
    m.a.update(|s| s.sub = "shared-sub".to_owned());
    let s = session(&m, support::TOM, 60).await;
    let started = start(&m, support::TOM, &s, "acme").await;

    let r = finish(&m, "/auth/oidc/acme/callback", &m.a, &started).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{r:?}");
    assert!(
        r.body.contains("already linked to someone else"),
        "{}",
        r.body
    );
    assert_eq!(
        identities(&m).await,
        [(ada.as_uuid(), "shared-sub".to_owned())]
    );
    assert!(r.set_cookie("wrapt_session").is_none());
}

#[tokio::test]
async fn a_disabled_provider_cannot_be_linked_and_another_providers_callback_refuses_the_intent() {
    let m = multi(true).await;
    let a = m.provider("acme-a", &m.a, true).await;
    m.provider("acme-b", &m.b, true).await;
    let s = session(&m, support::TOM, 60).await;

    // Another provider's callback refuses the intent, and the intent is spent either way.
    let started = start(&m, support::TOM, &s, "acme-a").await;
    let r = finish(&m, "/auth/oidc/acme-b/callback", &m.b, &started).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{r:?}");
    let r = finish(&m, "/auth/oidc/acme-a/callback", &m.a, &started).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "spent: {r:?}");
    // Google's callback refuses a generic provider's intent.
    let started = start(&m, support::TOM, &s, "acme-a").await;
    let r = finish(&m, "/auth/callback", &m.a, &started).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{r:?}");
    assert!(identities(&m).await.is_empty());

    // Disabled: no start, and an intent started before cannot finish.
    let started = start(&m, support::TOM, &s, "acme-a").await;
    m.f.identity
        .set_auth_provider_enabled(&m.admin(), a, false, None)
        .await
        .unwrap();
    let r =
        m.f.identity
            .sign_in_methods()
            .start_link(&cx(&m, support::TOM, 60), s.info.id, "acme-a")
            .await;
    assert!(matches!(r, Err(IdentityError::NotFound)), "{r:?}");
    let r = finish(&m, "/auth/oidc/acme-a/callback", &m.a, &started).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{r:?}");
    assert!(identities(&m).await.is_empty());
}

// (e)
#[tokio::test]
async fn signing_in_after_linking_finds_the_person_by_the_subject() {
    let m = multi(false).await;
    m.provider("acme", &m.a, true).await;
    m.a.update(|s| {
        s.sub = "tom-at-acme".to_owned();
        s.email = "tom.private@elsewhere.example".to_owned();
    });
    let s = session(&m, support::TOM, 60).await;
    let started = start(&m, support::TOM, &s, "acme").await;
    let r = finish(&m, "/auth/oidc/acme/callback", &m.a, &started).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{r:?}");

    // The provider's address is unknown to the instance: only the link identifies the person.
    let r = sign_in(&m, "acme", &m.a).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{r:?}");
    let who: (Uuid, String) = sqlx::query_as(
        "SELECT user_id, sign_in_method FROM identity.session WHERE sign_in_method = 'oidc'",
    )
    .fetch_one(m.f.test.admin())
    .await
    .unwrap();
    assert_eq!(who, (support::TOM.as_uuid(), "oidc".to_owned()));
    assert_eq!(m.users().await, 3, "nobody was provisioned");
}

// (g), the relink half
#[tokio::test]
async fn google_is_linked_unlinked_and_linked_again_through_the_google_callback() {
    let m = multi_with(true, |c| c.password.enabled = true).await;
    m.a.update(|s| {
        s.sub = "google-sub-tom".to_owned();
        s.email = "tom.private@elsewhere.example".to_owned();
    });
    store_password(&m.f, support::TOM, PASSWORD).await;
    let s = session(&m, support::TOM, 60).await;

    let started = start(&m, support::TOM, &s, "google").await;
    assert_eq!(
        query_param(started.authorize.as_str(), "redirect_uri").as_deref(),
        Some("http://localhost:5173/auth/callback")
    );
    let r = finish(&m, "/auth/callback", &m.a, &started).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{r:?}");
    assert_eq!(r.location(), "/settings/account?linked=1");
    let (sub, at): (Option<String>, Option<Timestamp>) =
        sqlx::query_as("SELECT google_sub, google_linked_at FROM identity.\"user\" WHERE id = $1")
            .bind(support::TOM.as_uuid())
            .fetch_one(m.f.test.admin())
            .await
            .unwrap();
    assert_eq!(sub.as_deref(), Some("google-sub-tom"));
    assert!(at.is_some(), "the link time is recorded");

    let service = m.f.identity.sign_in_methods();
    service
        .unlink(&cx(&m, support::TOM, 60), "google")
        .await
        .unwrap();
    let started = start(&m, support::TOM, &s, "google").await;
    let r = finish(&m, "/auth/callback", &m.a, &started).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{r:?}");
    let view = service.list(&cx(&m, support::TOM, 60)).await.unwrap();
    assert_eq!(view.identities.len(), 1);
    assert_eq!(view.identities[0].id, "google");
}

// (k)
#[tokio::test]
async fn a_revoked_or_stale_authorizing_session_refuses_the_link_and_changes_nothing() {
    let m = multi(false).await;
    m.provider("acme", &m.a, true).await;
    m.a.update(|s| s.sub = "tom-at-acme".to_owned());

    // Revoked between the start and the callback.
    let s = session(&m, support::TOM, 60).await;
    let started = start(&m, support::TOM, &s, "acme").await;
    query("UPDATE identity.session SET revoked_at = now() WHERE id = $1")
        .bind(s.info.id)
        .execute(m.f.test.admin())
        .await
        .unwrap();
    let r = finish(&m, "/auth/oidc/acme/callback", &m.a, &started).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{r:?}");
    assert!(
        r.body
            .contains("Your sign-in is no longer fresh. Start again."),
        "{}",
        r.body
    );
    assert!(identities(&m).await.is_empty());

    // A session whose authentication is older than the step-up window.
    let stale = session(&m, support::TOM, 20 * 60).await;
    let started = start(&m, support::TOM, &stale, "acme").await;
    let r = finish(&m, "/auth/oidc/acme/callback", &m.a, &started).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{r:?}");
    assert!(r.body.contains("no longer fresh"), "{}", r.body);
    assert!(identities(&m).await.is_empty());

    // Another session of the same person (or none) does not stand in for the authorizing one.
    let s = session(&m, support::TOM, 60).await;
    let other = session(&m, support::TOM, 60).await;
    let mut started = start(&m, support::TOM, &s, "acme").await;
    started.cookie = started
        .cookie
        .replace(cookie_pair(&s.set_cookie), cookie_pair(&other.set_cookie));
    let r = finish(&m, "/auth/oidc/acme/callback", &m.a, &started).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{r:?}");
    assert!(identities(&m).await.is_empty());
    let _ = TOM_EMAIL;
}

// (j), the part the identity router owns: nothing under /auth starts a link by GET.
#[tokio::test]
async fn no_get_route_starts_a_link() {
    let m = multi(false).await;
    m.provider("acme", &m.a, true).await;
    let s = session(&m, support::TOM, 60).await;
    let cookie = cookie_pair(&s.set_cookie).to_owned();
    for uri in [
        "/auth/oidc/acme/link",
        "/auth/link/acme",
        "/api/v1/me/sign-in-methods/acme:link",
    ] {
        let r = send(&m.router, get(uri, Some(&cookie))).await;
        assert!(
            r.status == StatusCode::NOT_FOUND || r.status == StatusCode::METHOD_NOT_ALLOWED,
            "{uri}: {r:?}"
        );
    }
    // The ordinary sign-in start never produces a link intent, whoever is signed in.
    let r = send(&m.router, get("/auth/oidc/acme?link=1", Some(&cookie))).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{r:?}");
    assert_eq!(count(&m, "link_login").await, 0);
    assert_eq!(count(&m, "oidc_login").await, 1);
}

// (l)
#[tokio::test]
async fn a_link_state_is_unknown_to_the_previous_callback_which_provisions_nothing() {
    let m = multi(false).await;
    m.provider("acme", &m.a, true).await;
    let s = session(&m, support::TOM, 60).await;
    let started = start(&m, support::TOM, &s, "acme").await;

    // The previous binary's `consume`, frozen: it reads `identity.oidc_login` only, so the state
    // of a link intent finds no row and its callback answers the invalid-request page (400,
    // "The sign-in request is invalid or has expired") before it reads a token or a user.
    let state_hash = sha2_hash(&started.state);
    let previous: Option<Vec<u8>> = sqlx::query_scalar(
        "DELETE FROM identity.oidc_login WHERE state_hash = $1
         RETURNING binding_hash",
    )
    .bind(state_hash.as_slice())
    .fetch_optional(m.f.test.admin())
    .await
    .unwrap();
    assert!(
        previous.is_none(),
        "an old callback cannot find a link state"
    );
    assert_eq!(count(&m, "link_login").await, 1, "the intent is untouched");
    assert_eq!(count(&m, "oidc_login").await, 0);
    assert_eq!(m.users().await, 3);
    assert_eq!(
        count(&m, "session").await,
        1,
        "only the authorizing session"
    );
}

fn sha2_hash(text: &str) -> [u8; 32] {
    use sha2::Digest as _;
    sha2::Sha256::digest(text.as_bytes()).into()
}

// (m)
#[tokio::test]
async fn the_privacy_handler_finds_exports_and_erases_a_pending_link_and_expiry_removes_it() {
    let m = multi(false).await;
    m.provider("acme", &m.a, true).await;
    let s = session(&m, support::TOM, 60).await;
    start(&m, support::TOM, &s, "acme").await;
    let tom = support::TOM.as_uuid();

    let found = m.f.identity.privacy_find(&[tom], &[]).await.unwrap();
    assert!(
        found
            .iter()
            .any(|f| f.store == "identity.link_login" && f.count == 1),
        "{found:?}"
    );
    let sections = m.f.identity.privacy_export(&[tom], &[]).await.unwrap();
    let section = sections
        .iter()
        .find(|s| s.store == "identity.link_login")
        .expect("a link_login section");
    assert_eq!(section.rows.len(), 1);
    let text = format!("{:?}", section.rows);
    for secret in ["verifier", "nonce", "hash", "state"] {
        assert!(!text.contains(secret), "{secret} in {text}");
    }
    assert!(text.contains("acme"), "names the provider: {text}");
    assert!(text.contains("expires_at"), "{text}");

    // Erasure deletes it with the person.
    let done =
        m.f.identity
            .privacy_erase(&[tom], &[], &[], &|_: &str| None)
            .await
            .unwrap();
    assert!(
        done.iter()
            .any(|d| d.store == "identity.link_login" && d.count == 1),
        "{done:?}"
    );
    assert_eq!(count(&m, "link_login").await, 0);

    // Expiry: a row past its ten minutes is swept by the next login or link start.
    let ada = m.member("ada@wrapt.example", Role::Member).await;
    let s = session(&m, ada, 60).await;
    start(&m, ada, &s, "acme").await;
    query("UPDATE identity.link_login SET expires_at = $1")
        .bind(ago(&m, 60))
        .execute(m.f.test.admin())
        .await
        .unwrap();
    let r = send(&m.router, get("/auth/oidc/acme", None)).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{r:?}");
    assert_eq!(
        count(&m, "link_login").await,
        0,
        "the expired intent is gone"
    );
}

// OS6g-2 review: a link must pass the eligibility rules of an ordinary sign-in.
async fn google_sub_of_tom(m: &Multi) -> Option<String> {
    query_scalar("SELECT google_sub FROM identity.\"user\" WHERE id = $1")
        .bind(support::TOM.as_uuid())
        .fetch_one(m.f.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_google_account_outside_the_workspace_domains_cannot_be_linked() {
    let m = multi_with(true, |c| c.password.enabled = true).await;
    store_password(&m.f, support::TOM, PASSWORD).await;
    m.a.update(|s| {
        s.sub = "google-sub-tom".to_owned();
        s.hd = Some("elsewhere.example".to_owned());
    });
    let s = session(&m, support::TOM, 60).await;
    let started = start(&m, support::TOM, &s, "google").await;
    let r = finish(&m, "/auth/callback", &m.a, &started).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{r:?}");
    assert_eq!(google_sub_of_tom(&m).await, None, "nothing is linked");

    // A consumer account has no `hd` at all.
    m.a.update(|s| s.hd = None);
    let started = start(&m, support::TOM, &s, "google").await;
    let r = finish(&m, "/auth/callback", &m.a, &started).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{r:?}");
    assert_eq!(google_sub_of_tom(&m).await, None);

    // An account inside the domains still links.
    m.a.update(|s| s.hd = Some("wrapt.example".to_owned()));
    let started = start(&m, support::TOM, &s, "google").await;
    let r = finish(&m, "/auth/callback", &m.a, &started).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{r:?}");
    assert_eq!(
        google_sub_of_tom(&m).await.as_deref(),
        Some("google-sub-tom")
    );
}

#[tokio::test]
async fn a_google_preset_made_through_the_registry_enforces_the_domain_rule_on_a_link() {
    let m = multi_with(false, |c| c.password.enabled = true).await;
    store_password(&m.f, support::TOM, PASSWORD).await;
    let admin = m.admin();
    let mut new = wrapt_identity::NewAuthProvider::oidc(
        "google",
        "Google",
        &m.a.issuer(),
        support::fake_issuer::CLIENT_ID,
    );
    new.preset = Some(wrapt_identity::Preset::Google);
    let id =
        m.f.identity
            .create_auth_provider(&admin, new)
            .await
            .unwrap()
            .id
            .unwrap();
    m.f.identity
        .set_auth_provider_secret(
            &admin,
            id,
            wrapt_config::Secret::new(support::fake_issuer::CLIENT_SECRET),
            None,
        )
        .await
        .unwrap();
    m.f.identity
        .set_auth_provider_enabled(&admin, id, true, None)
        .await
        .unwrap();
    m.a.update(|s| {
        s.sub = "google-sub-tom".to_owned();
        s.hd = Some("elsewhere.example".to_owned());
    });
    let s = session(&m, support::TOM, 60).await;
    let started = start(&m, support::TOM, &s, "google").await;
    let r = finish(&m, "/auth/callback", &m.a, &started).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{r:?}");
    assert_eq!(google_sub_of_tom(&m).await, None);
}

#[tokio::test]
async fn an_identity_without_a_usable_email_cannot_be_linked_and_the_lockout_is_impossible() {
    let m = multi_with(false, |c| c.password.enabled = true).await;
    store_password(&m.f, support::TOM, PASSWORD).await;
    m.provider("acme", &m.a, true).await;
    let s = session(&m, support::TOM, 60).await;

    for (verified, email) in [
        (false, "tom@elsewhere.example"),
        (true, ""),
        (true, "not-an-address"),
    ] {
        m.a.update(|spec| {
            spec.sub = "tom-at-acme".to_owned();
            spec.email = email.to_owned();
            spec.email_verified = verified;
        });
        let started = start(&m, support::TOM, &s, "acme").await;
        let r = finish(&m, "/auth/oidc/acme/callback", &m.a, &started).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{email:?} {r:?}");
        assert!(identities(&m).await.is_empty(), "{email:?}: nothing linked");
    }

    // Nothing ineligible is held, so there is no second method to trade the password for.
    let view =
        m.f.identity
            .sign_in_methods()
            .list(&cx(&m, support::TOM, 60))
            .await
            .unwrap();
    assert!(view.identities.is_empty(), "{view:?}");
}
