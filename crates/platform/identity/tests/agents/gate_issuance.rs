//! A pending person (ADR-0109 §4) is issued no credential: personal access tokens, agent grants
//! and tokens, gateway tickets and the CLI login all refuse them with `onboarding_required`.
//! Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::time::Duration;

use axum::body::Body;
use ed25519_dalek::SigningKey;
use ed25519_dalek::pkcs8::EncodePrivateKey as _;
use http::{Method, Request, StatusCode, header};
use serde_json::json;
use support::web::{get, origin_env, send};
use support::{
    Fixture, MAYA, TOM, base_config, cookie_pair, fixture, fixture_with, member_cx, pending_user,
    seeds,
};
use wrapt_config::Secret;
use wrapt_core::id::UserId;
use wrapt_core::principal::DataClass;
use wrapt_core::time::Timestamp;
use wrapt_core::{Clock as _, ErrorCode, HasErrorCode};
use wrapt_db::Tx;
use wrapt_identity::{
    AgentGrant, Binding, CreatePat, IdentityError, NewAgentGrant, SCHEMA, StartSession, TicketError,
};
use wrapt_testkit::system_ctx;

const ORIGIN: &str = "http://localhost:5173";
const REDIRECT: &str = "http://127.0.0.1:43111/callback";
const STATE: &str = "state-0123456789_abcdef-XYZ";
const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
const CHALLENGE: &str = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";

async fn seeded() -> Fixture {
    let f = fixture().await;
    f.identity.seed_users(&seeds()).await.unwrap();
    f.sink.take();
    f
}

fn is_onboarding_required(e: &IdentityError) -> bool {
    matches!(e, IdentityError::OnboardingRequired)
        && e.error_code() == ErrorCode::OnboardingRequired
}

#[tokio::test]
async fn a_pending_user_cannot_create_a_personal_access_token() {
    let f = seeded().await;
    let request = || CreatePat {
        name: "ci".to_owned(),
        scopes: None,
        expires_in_days: None,
    };
    f.identity
        .tokens()
        .create(&member_cx(&f, TOM), request())
        .await
        .unwrap();
    pending_user(&f, TOM).await;
    let e = f
        .identity
        .tokens()
        .create(&member_cx(&f, TOM), request())
        .await
        .unwrap_err();
    assert!(is_onboarding_required(&e), "{e:?}");
    // Nothing else changed: the person has the one token from before.
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM identity.pat WHERE user_id = $1")
        .bind(TOM.as_uuid())
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(n, 1);
}

fn grant_for(f: &Fixture, user: UserId, sandbox: &str) -> NewAgentGrant {
    NewAgentGrant {
        tools: None,
        on_behalf_of: user,
        subject: "TH-1".parse().unwrap(),
        scopes: vec!["tasks:read".parse().unwrap()],
        data_classes: vec![DataClass::Revenue],
        resource_limit: None,
        toolsets: vec!["core".to_owned()],
        policies: json!({"*": {"mode": "deny"}}),
        binding: Binding::Sandbox,
        sandbox_id: Some(sandbox.to_owned()),
        expires_at: Timestamp::from_jiff(
            f.clock
                .now()
                .as_jiff()
                .checked_add(jiff::SignedDuration::from_secs(7200))
                .unwrap(),
        ),
        project_id: None,
    }
}

async fn issue_grant(
    f: &Fixture,
    user: UserId,
    sandbox: &str,
) -> Result<AgentGrant, IdentityError> {
    let cx = member_cx(f, user);
    let mut tx = Tx::begin(f.test.db(), SCHEMA, &cx).await.unwrap();
    match f
        .identity
        .agent_grants()
        .issue(&mut tx, &cx, grant_for(f, user, sandbox))
        .await
    {
        Ok(g) => {
            tx.commit().await.unwrap();
            Ok(g)
        }
        Err(e) => {
            tx.rollback().await.unwrap();
            Err(e)
        }
    }
}

#[tokio::test]
async fn a_pending_user_gets_no_agent_grant_and_no_agent_token() {
    let f = seeded().await;
    let live = issue_grant(&f, TOM, "sbx-live").await.unwrap();
    pending_user(&f, TOM).await;

    let e = issue_grant(&f, TOM, "sbx-new").await.unwrap_err();
    assert!(is_onboarding_required(&e), "{e:?}");

    // A grant that exists from before gets no token either.
    let sys = system_ctx(f.clock.clone());
    let e = f
        .identity
        .agent_grants()
        .mint_token(&sys, live.id)
        .await
        .unwrap_err();
    assert!(is_onboarding_required(&e), "{e:?}");

    // An onboarded person is unaffected.
    issue_grant(&f, MAYA, "sbx-maya").await.unwrap();
}

#[tokio::test]
async fn a_pending_user_gets_no_gateway_ticket() {
    let mut config = base_config();
    let key = SigningKey::from_bytes(&[7; 32]);
    config.tickets.signing_key = Some(Secret::new(
        key.to_pkcs8_pem(Default::default()).unwrap().to_string(),
    ));
    let f = fixture_with(config, vec![]).await;
    f.identity.seed_users(&seeds()).await.unwrap();
    let issue = |user: UserId| {
        let f = &f;
        async move {
            f.identity
                .tickets()
                .issue(
                    &member_cx(f, user),
                    "test-gateway",
                    user,
                    json!({}),
                    Duration::from_secs(30),
                )
                .await
        }
    };
    issue(TOM).await.unwrap();
    pending_user(&f, TOM).await;
    let e = issue(TOM).await.unwrap_err();
    assert!(
        matches!(&e, TicketError::Identity(inner) if is_onboarding_required(inner)),
        "{e:?}"
    );
    assert_eq!(e.error_code(), ErrorCode::OnboardingRequired);
    issue(MAYA).await.unwrap();
}

async fn session(f: &Fixture, user: UserId) -> (String, String) {
    let mut start = StartSession::new(user, wrapt_identity::SignInMethod::Password);
    start.auth_time = Some(f.clock.now());
    let s = f.identity.start_session(start).await.unwrap();
    (cookie_pair(&s.set_cookie).to_owned(), s.info.csrf_token)
}

fn authorize_uri() -> String {
    let query = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs([
            ("response_type", "code"),
            ("redirect_uri", REDIRECT),
            ("state", STATE),
            ("code_challenge", CHALLENGE),
            ("code_challenge_method", "S256"),
        ])
        .finish();
    format!("/auth/cli/authorize?{query}")
}

fn consent(cookie: &str, csrf: &str) -> Request<Body> {
    Request::builder()
        .method(Method::POST)
        .uri("/auth/cli/authorize")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::COOKIE, cookie)
        .header("x-csrf-token", csrf)
        .header(header::ORIGIN, ORIGIN)
        .body(Body::from(
            json!({"state": STATE, "redirect_uri": REDIRECT, "code_challenge": CHALLENGE,
                   "decision": "allow"})
            .to_string(),
        ))
        .unwrap()
}

fn token_request(code: &str) -> Request<Body> {
    let body = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs([
            ("grant_type", "authorization_code"),
            ("code", code),
            ("code_verifier", VERIFIER),
            ("redirect_uri", REDIRECT),
        ])
        .finish();
    Request::builder()
        .method(Method::POST)
        .uri("/api/v1/auth/token")
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(body))
        .unwrap()
}

#[tokio::test]
async fn the_cli_login_refuses_a_pending_user_at_the_page_the_consent_and_the_exchange() {
    let (f, router) = origin_env(ORIGIN).await;
    f.identity.seed_users(&seeds()).await.unwrap();

    // The page and the consent post.
    let (cookie, csrf) = session(&f, TOM).await;
    let ok = send(&router, get(&authorize_uri(), Some(&cookie))).await;
    assert_eq!(ok.status, StatusCode::OK);
    // A code issued while onboarded, to exchange after the gate came back.
    let allowed = send(&router, consent(&cookie, &csrf)).await;
    assert_eq!(allowed.status, StatusCode::OK, "{allowed:?}");
    let redirect = serde_json::from_str::<serde_json::Value>(&allowed.body).unwrap()["redirect"]
        .as_str()
        .unwrap()
        .to_owned();
    let code = url::Url::parse(&redirect)
        .unwrap()
        .query_pairs()
        .find(|(k, _)| k == "code")
        .unwrap()
        .1
        .into_owned();

    pending_user(&f, TOM).await;
    let page = send(&router, get(&authorize_uri(), Some(&cookie))).await;
    assert_eq!(page.status, StatusCode::FORBIDDEN, "{page:?}");
    assert!(!page.body.contains("id=\"consent\""));
    let post = send(&router, consent(&cookie, &csrf)).await;
    assert_eq!(post.status, StatusCode::FORBIDDEN, "{post:?}");
    assert!(post.body.contains("onboarding_required"), "{post:?}");

    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM identity.pat")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    let exchanged = send(&router, token_request(&code)).await;
    assert_eq!(exchanged.status, StatusCode::FORBIDDEN, "{exchanged:?}");
    assert!(!exchanged.body.contains("access_token"));
    let after: i64 = sqlx::query_scalar("SELECT count(*) FROM identity.pat")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(n, after, "no token was created");

    // Another person's login is unaffected.
    let (cookie, _) = session(&f, MAYA).await;
    assert_eq!(
        send(&router, get(&authorize_uri(), Some(&cookie)))
            .await
            .status,
        StatusCode::OK
    );
}
