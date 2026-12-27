//! The provider check after a move (OV4g plan D6): an admin starts an ordinary OIDC
//! authorization at this instance's own callback; the normal callback sees the purpose, exchanges
//! the code with this instance's credentials, records the outcome and signs nobody in. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use http::StatusCode;
use support::generic::{Multi, ORIGIN, multi, sign_in, urlencode};
use support::web::{get, send};
use support::{MAYA, TOM, admin_cx, member_cx};
use url::Url;
use wrapt_core::principal::Role;
use wrapt_identity::IdentityError;
use wrapt_identity::provider_check::{CheckStatus, ProviderCheck};

/// `GET <callback>?code=..&state=..` without a binding cookie: the browser of a check is the
/// admin's, and the check needs no sign-in cookie.
async fn finish(m: &Multi, path: &str, code: &str, state: &str) -> support::web::Resp {
    let uri = format!("{path}?code={}&state={}", urlencode(code), urlencode(state));
    send(&m.router, get(&uri, None)).await
}

fn state_of(url: &Url) -> String {
    url.query_pairs()
        .find(|(k, _)| k == "state")
        .unwrap()
        .1
        .into_owned()
}

async fn checks(m: &Multi) -> Vec<ProviderCheck> {
    m.f.identity.provider_checks(&m.admin()).await.unwrap()
}

#[tokio::test]
async fn a_passing_check_is_recorded_and_signs_nobody_in() {
    let m = multi(false).await;
    let acme = m.provider("acme", &m.a, true).await;
    let (users, sessions) = (m.users().await, m.sessions().await);

    let start =
        m.f.identity
            .start_provider_check(&m.admin(), acme)
            .await
            .unwrap();
    let url = Url::parse(&start).unwrap();
    let redirect: String = url
        .query_pairs()
        .find(|(k, _)| k == "redirect_uri")
        .unwrap()
        .1
        .into_owned();
    assert_eq!(redirect, format!("{ORIGIN}/auth/oidc/acme/callback"));
    let code = m.a.approve(&url);
    let response = finish(&m, "/auth/oidc/acme/callback", &code, &state_of(&url)).await;
    assert_eq!(response.status, StatusCode::SEE_OTHER, "{response:?}");
    assert_eq!(response.location(), "/settings/move");
    assert!(
        response
            .set_cookies()
            .iter()
            .all(|c| !c.contains("wrapt_session"))
    );

    let found = checks(&m).await;
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].provider_id, acme);
    assert_eq!(found[0].origin, ORIGIN);
    assert_eq!(found[0].status, CheckStatus::Passed);
    assert_eq!(found[0].reason, None);
    assert_eq!(found[0].checked_by, Some(MAYA));
    assert_eq!((m.users().await, m.sessions().await), (users, sessions));

    // The state was spent: a replay of the same callback is refused and changes nothing.
    let again = finish(
        &m,
        "/auth/oidc/acme/callback",
        &m.a.approve(&url),
        &state_of(&url),
    )
    .await;
    assert_eq!(again.status, StatusCode::BAD_REQUEST);
    assert_eq!(checks(&m).await.len(), 1);
}

#[tokio::test]
async fn a_refused_exchange_is_recorded_as_failed_with_the_reason() {
    let m = multi(false).await;
    let acme = m.provider("acme", &m.a, true).await;
    let start =
        m.f.identity
            .start_provider_check(&m.admin(), acme)
            .await
            .unwrap();
    let url = Url::parse(&start).unwrap();
    // The issuer granted the code for another redirect address, as it does when the new address
    // is not on the provider's allowed list: the exchange with ours is refused.
    let mut other = url.clone();
    other.set_query(None);
    for (k, v) in url.query_pairs() {
        let v = if k == "redirect_uri" {
            "https://old.example/auth/oidc/acme/callback".into()
        } else {
            v.into_owned()
        };
        other.query_pairs_mut().append_pair(&k, &v);
    }
    let code = m.a.approve(&other);
    let response = finish(&m, "/auth/oidc/acme/callback", &code, &state_of(&url)).await;
    assert_eq!(response.status, StatusCode::SEE_OTHER, "{response:?}");
    assert_eq!(response.location(), "/settings/move");
    let found = checks(&m).await;
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].status, CheckStatus::Failed);
    let reason = found[0].reason.as_deref().unwrap();
    assert!(
        reason.contains(&format!("{ORIGIN}/auth/oidc/acme/callback")),
        "{reason}"
    );
    assert!(reason.contains("redirect"), "{reason}");
    assert_eq!(m.sessions().await, 0);
}

#[tokio::test]
async fn a_provider_error_answer_is_recorded_as_failed() {
    let m = multi(false).await;
    let acme = m.provider("acme", &m.a, true).await;
    let start =
        m.f.identity
            .start_provider_check(&m.admin(), acme)
            .await
            .unwrap();
    let state = state_of(&Url::parse(&start).unwrap());
    let uri = format!(
        "/auth/oidc/acme/callback?error=redirect_uri_mismatch&state={}",
        urlencode(&state)
    );
    let response = send(&m.router, get(&uri, None)).await;
    assert_eq!(response.status, StatusCode::SEE_OTHER, "{response:?}");
    assert_eq!(checks(&m).await[0].status, CheckStatus::Failed);
}

#[tokio::test]
async fn a_check_state_is_refused_at_another_providers_callback() {
    let m = multi(false).await;
    let acme = m.provider("acme", &m.a, true).await;
    m.provider("beta", &m.b, true).await;
    let start =
        m.f.identity
            .start_provider_check(&m.admin(), acme)
            .await
            .unwrap();
    let url = Url::parse(&start).unwrap();
    let code = m.a.approve(&url);
    let response = finish(&m, "/auth/oidc/beta/callback", &code, &state_of(&url)).await;
    assert_eq!(response.status, StatusCode::BAD_REQUEST);
    assert!(checks(&m).await.is_empty());
}

#[tokio::test]
async fn google_is_checked_through_its_own_callback() {
    let m = multi(true).await;
    let google =
        m.f.identity
            .providers_with_callbacks(&m.admin())
            .await
            .unwrap()
            .into_iter()
            .find(|p| p.slug == "google")
            .unwrap();
    assert_eq!(google.callback_path, "/auth/callback");
    let start =
        m.f.identity
            .start_provider_check(&m.admin(), google.id)
            .await
            .unwrap();
    let url = Url::parse(&start).unwrap();
    let code = m.a.approve(&url);
    let response = finish(&m, "/auth/callback", &code, &state_of(&url)).await;
    assert_eq!(response.status, StatusCode::SEE_OTHER, "{response:?}");
    assert_eq!(checks(&m).await[0].status, CheckStatus::Passed);
    assert_eq!(m.sessions().await, 0);
}

#[tokio::test]
async fn a_plain_sign_in_still_works_beside_a_check() {
    let m = multi(false).await;
    let acme = m.provider("acme", &m.a, true).await;
    m.member("ada@wrapt.example", Role::Member).await;
    let _pending =
        m.f.identity
            .start_provider_check(&m.admin(), acme)
            .await
            .unwrap();
    let response = sign_in(&m, "acme", &m.a).await;
    assert_eq!(response.status, StatusCode::SEE_OTHER, "{response:?}");
    assert_eq!(m.sessions().await, 1);
    assert!(checks(&m).await.is_empty());
}

#[tokio::test]
async fn providers_are_listed_with_their_callback_paths_and_only_an_admin_may_check() {
    let m = multi(false).await;
    let acme = m.provider("acme", &m.a, true).await;
    let list =
        m.f.identity
            .providers_with_callbacks(&m.admin())
            .await
            .unwrap();
    let found = list.iter().find(|p| p.id == acme).unwrap();
    assert_eq!(found.slug, "acme");
    assert_eq!(found.display_name, "Acme acme");
    assert_eq!(found.callback_path, "/auth/oidc/acme/callback");
    assert!(found.enabled);

    let member = member_cx(&m.f, TOM);
    assert!(matches!(
        m.f.identity.start_provider_check(&member, acme).await,
        Err(IdentityError::NotFound)
    ));
    assert!(
        m.f.identity
            .providers_with_callbacks(&member)
            .await
            .is_err()
    );
    // A stale sign-in is asked to sign in again first.
    let stale = admin_cx(&m.f, MAYA, 3 * 60 * 60);
    assert!(
        m.f.identity
            .start_provider_check(&stale, acme)
            .await
            .is_err()
    );
}
