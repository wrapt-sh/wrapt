//! The OIDC provider Test (OS6g-3, ADR-0120 section 3): `Identity::test_auth_provider` checks an
//! issuer's discovery document and keys the way the live sign-in reads them, answers with closed
//! codes only, never touches a client secret and records an audit event without secrets. Uses the
//! local fake issuer; needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::time::{Duration, Instant};

use support::fake_issuer::{CLIENT_SECRET, Discovery, Jwks, closed_port_url};
use support::generic::{Multi, multi};
use support::{MAYA, TOM, admin_cx, member_cx};
use uuid::Uuid;
use wrapt_authz::AuthzError;
use wrapt_identity::{
    IdentityError, IdentityEvent, NewAuthProvider, ProviderTestResult, ProviderTestTarget,
};

fn draft(issuer: &str) -> ProviderTestTarget {
    ProviderTestTarget::Draft {
        issuer_url: issuer.to_owned(),
        slug: None,
    }
}

async fn run(m: &Multi, target: ProviderTestTarget) -> ProviderTestResult {
    m.f.identity
        .test_auth_provider(&m.admin(), target)
        .await
        .unwrap()
}

/// `id:status` or `id:status:code`, in order.
fn lines(r: &ProviderTestResult) -> Vec<String> {
    r.checks
        .iter()
        .map(|c| match c.code {
            Some(code) => format!("{}:{}:{}", c.id.as_str(), c.status.as_str(), code.as_str()),
            None => format!("{}:{}", c.id.as_str(), c.status.as_str()),
        })
        .collect()
}

fn tested(m: &Multi) -> Vec<IdentityEvent> {
    m.f.sink
        .take()
        .into_iter()
        .filter(|e| matches!(e, IdentityEvent::AuthProviderTested { .. }))
        .collect()
}

#[tokio::test]
async fn a_good_issuer_passes_every_check_and_is_audited_without_the_issuer() {
    let m = multi(false).await;
    let r = run(&m, draft(&m.a.issuer())).await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        lines(&r),
        [
            "discovery:pass",
            "issuer:pass",
            "endpoints:pass",
            "jwks:pass"
        ]
    );
    assert_eq!(r.issuer_url, m.a.issuer());
    assert_eq!(r.redirect_uri, None, "a draft without a slug has no path");
    assert_eq!((m.a.discovery_hits(), m.a.jwks_hits()), (1, 1));
    assert_eq!(m.a.token_hits(), 0, "the token endpoint is never called");
    let events = tested(&m);
    assert_eq!(events.len(), 1, "{events:?}");
    assert!(matches!(
        &events[0],
        IdentityEvent::AuthProviderTested { provider_id: None, slug: None, ok: true, failed, by }
            if failed.is_empty() && *by == MAYA
    ));
    assert!(!format!("{events:?}").contains(&m.a.issuer()));
}

#[tokio::test]
async fn a_draft_slug_shapes_the_redirect_uri_and_is_validated() {
    let m = multi(false).await;
    let r = run(
        &m,
        ProviderTestTarget::Draft {
            issuer_url: m.a.issuer(),
            slug: Some("acme-sso".to_owned()),
        },
    )
    .await;
    assert_eq!(
        r.redirect_uri.as_deref(),
        Some("http://localhost:5173/auth/oidc/acme-sso/callback")
    );
    let events = tested(&m);
    assert!(matches!(
        &events[0],
        IdentityEvent::AuthProviderTested { slug: Some(s), .. } if s == "acme-sso"
    ));
    let bad =
        m.f.identity
            .test_auth_provider(
                &m.admin(),
                ProviderTestTarget::Draft {
                    issuer_url: m.a.issuer(),
                    slug: Some("Not A Slug".to_owned()),
                },
            )
            .await;
    assert!(matches!(bad, Err(IdentityError::Invalid(_))), "{bad:?}");
}

#[tokio::test]
async fn a_configured_provider_is_tested_by_id_with_its_own_redirect_uri() {
    let m = multi(false).await;
    let id = m.provider("acme", &m.a, false).await;
    m.f.sink.take();
    let r = run(&m, ProviderTestTarget::Provider(id)).await;
    assert!(r.ok, "{r:?}");
    assert_eq!(
        r.redirect_uri.as_deref(),
        Some("http://localhost:5173/auth/oidc/acme/callback")
    );
    let events = tested(&m);
    assert!(matches!(
        &events[0],
        IdentityEvent::AuthProviderTested { provider_id: Some(p), slug: Some(s), ok: true, .. }
            if *p == id && s == "acme"
    ));
}

#[tokio::test]
async fn the_client_secret_is_never_read_returned_or_recorded() {
    let m = multi(false).await;
    let id = m.provider("acme", &m.a, false).await;
    m.f.sink.take();
    let r = run(&m, ProviderTestTarget::Provider(id)).await;
    let events = tested(&m);
    let text = format!("{r:?} {events:?}");
    assert!(!text.contains(CLIENT_SECRET) && !text.contains("client-id.example"));
    assert_eq!(m.a.token_hits(), 0);
    // Even with the sealed secret unreadable (a wrong key), the test still answers.
    let (other, _) = support::another(&m.f, {
        let mut c = support::base_config();
        c.provider_secret_key = Some(wrapt_config::Secret::new(base64_key(&[9_u8; 32])));
        c
    });
    let r = other
        .test_auth_provider(&m.admin(), ProviderTestTarget::Provider(id))
        .await
        .unwrap();
    assert!(r.ok, "the secret is not needed: {r:?}");
}

fn base64_key(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

#[tokio::test]
async fn another_issuer_in_the_document_fails_the_issuer_check_and_skips_the_keys() {
    let m = multi(false).await;
    m.a.set_discovery(Discovery::WrongIssuer);
    let r = run(&m, draft(&m.a.issuer())).await;
    assert!(!r.ok);
    assert_eq!(
        lines(&r),
        [
            "discovery:pass",
            "issuer:fail:issuer_mismatch",
            "endpoints:pass",
            "jwks:skipped"
        ]
    );
    assert_eq!(
        m.a.jwks_hits(),
        0,
        "keys of a mismatched document are not fetched"
    );
    let events = tested(&m);
    assert!(matches!(
        &events[0],
        IdentityEvent::AuthProviderTested { ok: false, failed, .. }
            if failed == &["issuer_mismatch"]
    ));
}

#[tokio::test]
async fn a_missing_authorization_or_token_endpoint_fails_the_endpoints_check() {
    let m = multi(false).await;
    m.a.set_discovery(Discovery::MissingAuthorizationEndpoint);
    let r = run(&m, draft(&m.a.issuer())).await;
    assert!(!r.ok);
    assert_eq!(
        lines(&r),
        [
            "discovery:pass",
            "issuer:pass",
            "endpoints:fail:missing_authorization_endpoint",
            "jwks:pass"
        ]
    );
    m.a.set_discovery(Discovery::MissingTokenEndpoint);
    let r = run(&m, draft(&m.a.issuer())).await;
    assert_eq!(
        lines(&r)[2],
        "endpoints:fail:missing_token_endpoint",
        "{r:?}"
    );
}

#[tokio::test]
async fn a_missing_jwks_uri_fails_the_jwks_check() {
    let m = multi(false).await;
    m.a.set_discovery(Discovery::MissingJwksUri);
    let r = run(&m, draft(&m.a.issuer())).await;
    assert!(!r.ok);
    assert_eq!(
        lines(&r),
        [
            "discovery:pass",
            "issuer:pass",
            "endpoints:pass",
            "jwks:fail:missing_jwks_uri"
        ]
    );
}

#[tokio::test]
async fn unreachable_or_failing_keys_fail_the_jwks_check() {
    let m = multi(false).await;
    m.a.set_jwks_uri(&format!("{}jwks", closed_port_url()));
    let r = run(&m, draft(&m.a.issuer())).await;
    assert_eq!(lines(&r)[3], "jwks:fail:jwks_unreachable", "{r:?}");
    assert!(!r.ok);

    let m = multi(false).await;
    m.a.set_jwks_mode(Jwks::Down);
    let r = run(&m, draft(&m.a.issuer())).await;
    assert_eq!(lines(&r)[3], "jwks:fail:bad_status", "{r:?}");
}

#[tokio::test]
async fn a_key_set_without_a_usable_key_fails() {
    for mode in [Jwks::Empty, Jwks::EncryptionOnly, Jwks::OtherAlgorithm] {
        let m = multi(false).await;
        m.a.set_jwks_mode(mode);
        let r = run(&m, draft(&m.a.issuer())).await;
        assert!(!r.ok, "{mode:?}");
        assert_eq!(lines(&r)[3], "jwks:fail:no_usable_key", "{mode:?} {r:?}");
    }
}

#[tokio::test]
async fn a_key_with_malformed_rsa_parameters_is_not_usable() {
    for mode in [
        Jwks::MalformedModulus,
        Jwks::MalformedExponent,
        Jwks::ZeroExponent,
        Jwks::EmptyModulus,
    ] {
        let m = multi(false).await;
        m.a.set_jwks_mode(mode);
        let r = run(&m, draft(&m.a.issuer())).await;
        assert!(!r.ok, "{mode:?}");
        assert_eq!(lines(&r)[3], "jwks:fail:no_usable_key", "{mode:?} {r:?}");
    }
    // A good key beside broken ones still passes.
    let m = multi(false).await;
    m.a.set_jwks_mode(Jwks::BrokenThenGood);
    let r = run(&m, draft(&m.a.issuer())).await;
    assert!(r.ok, "{r:?}");
}

#[tokio::test]
async fn the_key_set_may_be_served_as_a_jwk_set_but_not_as_html() {
    let m = multi(false).await;
    m.a.set_jwks_content_type("application/jwk-set+json; charset=utf-8");
    let r = run(&m, draft(&m.a.issuer())).await;
    assert!(r.ok, "{r:?}");

    let m = multi(false).await;
    m.a.set_jwks_content_type("text/html");
    let r = run(&m, draft(&m.a.issuer())).await;
    assert_eq!(lines(&r)[3], "jwks:fail:not_json", "{r:?}");
}

#[tokio::test]
async fn a_missing_content_type_passes_like_the_live_sign_in() {
    // `openidconnect` 4.0.1 `check_content_type` accepts a missing header and rejects a wrong one.
    let m = multi(false).await;
    m.a.set_jwks_content_type("");
    let r = run(&m, draft(&m.a.issuer())).await;
    assert!(r.ok, "{r:?}");

    let m = multi(false).await;
    m.a.set_discovery(Discovery::NoContentType);
    let r = run(&m, draft(&m.a.issuer())).await;
    assert!(r.ok, "{r:?}");
}

#[tokio::test]
async fn a_draft_named_google_shows_the_google_callback() {
    let m = multi(false).await;
    let r = run(
        &m,
        ProviderTestTarget::Draft {
            issuer_url: m.a.issuer(),
            slug: Some("google".to_owned()),
        },
    )
    .await;
    assert_eq!(
        r.redirect_uri.as_deref(),
        Some("http://localhost:5173/auth/callback")
    );
}

#[tokio::test]
async fn a_document_the_sign_in_would_refuse_never_passes() {
    let m = multi(false).await;
    // `response_types_supported` is required by the standard and by `openidconnect`.
    m.a.set_discovery(Discovery::MissingResponseTypes);
    let r = run(&m, draft(&m.a.issuer())).await;
    assert!(!r.ok);
    assert_eq!(
        lines(&r),
        [
            "discovery:fail:not_json",
            "issuer:skipped",
            "endpoints:skipped",
            "jwks:skipped"
        ]
    );
    assert_eq!(m.a.jwks_hits(), 0);
}

#[tokio::test]
async fn a_wrong_content_type_fails_discovery() {
    let m = multi(false).await;
    m.a.set_discovery(Discovery::TextContentType);
    let r = run(&m, draft(&m.a.issuer())).await;
    assert!(!r.ok);
    assert_eq!(lines(&r)[0], "discovery:fail:not_json", "{r:?}");
    assert_eq!(
        lines(&r)[1..],
        ["issuer:skipped", "endpoints:skipped", "jwks:skipped"]
    );
}

#[tokio::test]
async fn an_error_status_and_a_missing_document_have_their_own_codes() {
    let m = multi(false).await;
    m.a.set_down(true);
    let r = run(&m, draft(&m.a.issuer())).await;
    assert_eq!(lines(&r)[0], "discovery:fail:bad_status", "{r:?}");
    let m = multi(false).await;
    let r = run(&m, draft(&format!("{}/no-such-tenant", m.a.issuer()))).await;
    assert_eq!(lines(&r)[0], "discovery:fail:not_found", "{r:?}");
}

#[tokio::test]
async fn an_unreachable_issuer_fails_discovery_and_skips_the_rest() {
    let m = multi(false).await;
    let url = closed_port_url().as_str().trim_end_matches('/').to_owned();
    let r = run(&m, draft(&url)).await;
    assert!(!r.ok);
    assert_eq!(
        lines(&r),
        [
            "discovery:fail:unreachable",
            "issuer:skipped",
            "endpoints:skipped",
            "jwks:skipped"
        ]
    );
    // The code is coarse: no URL, host, port or error text anywhere in the result.
    let text = format!("{r:?}");
    assert!(
        !text.contains("refused") && !text.contains("os error"),
        "{text}"
    );
}

#[tokio::test]
async fn a_stalled_issuer_times_out_within_the_deadline_and_is_still_audited() {
    let m = multi(false).await;
    m.a.set_discovery(Discovery::Stall);
    let started = Instant::now();
    let r = run(&m, draft(&m.a.issuer())).await;
    let took = started.elapsed();
    assert!(took < Duration::from_secs(7), "{took:?}");
    assert!(!r.ok);
    assert_eq!(
        lines(&r),
        [
            "discovery:fail:timeout",
            "issuer:skipped",
            "endpoints:skipped",
            "jwks:skipped"
        ]
    );
    let events = tested(&m);
    assert!(matches!(
        &events[0],
        IdentityEvent::AuthProviderTested { ok: false, failed, .. } if failed == &["timeout"]
    ));
}

#[tokio::test]
async fn a_discovery_redirect_is_not_followed() {
    let m = multi(false).await;
    m.a.set_discovery(Discovery::Redirect);
    let r = run(&m, draft(&m.a.issuer())).await;
    assert!(!r.ok);
    assert_eq!(lines(&r)[0], "discovery:fail:bad_status", "{r:?}");
    assert_eq!(m.a.discovery_hits(), 1, "one request, no hop");
}

#[tokio::test]
async fn bad_input_and_unknown_ids_are_refused_before_any_request() {
    let m = multi(false).await;
    let admin = m.admin();
    for issuer in [
        "",
        "not a url",
        "http://idp.example",
        "https://u:p@idp.example",
    ] {
        let e = m.f.identity.test_auth_provider(&admin, draft(issuer)).await;
        assert!(
            matches!(e, Err(IdentityError::Invalid(_))),
            "{issuer}: {e:?}"
        );
    }
    let e =
        m.f.identity
            .test_auth_provider(&admin, ProviderTestTarget::Provider(Uuid::now_v7()))
            .await;
    assert!(matches!(e, Err(IdentityError::NotFound)), "{e:?}");
    // The password row has no issuer to test.
    let list = m.f.identity.list_auth_providers(&admin).await.unwrap();
    let password = list.iter().find(|p| p.slug == "password").unwrap();
    let e =
        m.f.identity
            .test_auth_provider(&admin, ProviderTestTarget::Provider(password.id.unwrap()))
            .await;
    assert!(matches!(e, Err(IdentityError::Invalid(_))), "{e:?}");
    assert!(tested(&m).is_empty(), "a refused test is not recorded");
    assert_eq!(m.a.discovery_hits(), 0);
}

#[tokio::test]
async fn only_an_admin_with_a_fresh_sign_in_may_test() {
    let m = multi(false).await;
    let issuer = m.a.issuer();
    let member = member_cx(&m.f, TOM);
    let e =
        m.f.identity
            .test_auth_provider(&member, draft(&issuer))
            .await;
    assert!(matches!(e, Err(IdentityError::NotFound)), "{e:?}");
    let stale = admin_cx(&m.f, MAYA, 3_600);
    let e =
        m.f.identity
            .test_auth_provider(&stale, draft(&issuer))
            .await;
    assert!(
        matches!(e, Err(IdentityError::Authz(AuthzError::StepUpRequired))),
        "{e:?}"
    );
    assert_eq!(m.a.discovery_hits(), 0, "nothing was fetched for them");
    assert!(tested(&m).is_empty());
}

#[tokio::test]
async fn a_draft_and_a_configured_provider_are_not_changed_by_testing() {
    let m = multi(false).await;
    let id = m.provider("acme", &m.a, false).await;
    let before =
        m.f.identity
            .get_auth_provider(&m.admin(), id)
            .await
            .unwrap();
    run(&m, ProviderTestTarget::Provider(id)).await;
    let after =
        m.f.identity
            .get_auth_provider(&m.admin(), id)
            .await
            .unwrap();
    assert_eq!(before, after, "no revision bump");
    let created =
        m.f.identity
            .create_auth_provider(
                &m.admin(),
                NewAuthProvider::oidc("other", "Other", &m.b.issuer(), "client"),
            )
            .await;
    assert!(created.is_ok());
}
