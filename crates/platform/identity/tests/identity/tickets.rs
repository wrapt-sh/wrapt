//! Single-use gateway tickets (ADR-0009, AG4 G2). Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ed25519_dalek::SigningKey;
use ed25519_dalek::pkcs8::{EncodePrivateKey, EncodePublicKey};
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use support::{Fixture, TOM, advance, base_config, fixture, fixture_with, member_cx, seeds};
use uuid::Uuid;
use wrapt_config::Secret;
use wrapt_core::time::Clock;
use wrapt_core::{Ctx, Timestamp};
use wrapt_identity::{Identity, IdentityDeps, IdentityError, IdentityEvent, TicketError};

const AUDIENCE: &str = "test-gateway";

fn key(seed: u8) -> SigningKey {
    SigningKey::from_bytes(&[seed; 32])
}

fn pem(seed: u8) -> String {
    key(seed)
        .to_pkcs8_pem(Default::default())
        .unwrap()
        .to_string()
}

async fn configured() -> Fixture {
    let mut config = base_config();
    config.tickets.signing_key = Some(Secret::new(pem(7)));
    let f = fixture_with(config, vec![]).await;
    f.identity.seed_users(&seeds()).await.unwrap();
    f.sink.take();
    f
}

fn system(f: &Fixture) -> Ctx {
    Ctx::system("tickets-test", f.clock.clone())
}

async fn issue(f: &Fixture, ttl: u64) -> wrapt_identity::IssuedTicket {
    f.identity
        .tickets()
        .issue(
            &member_cx(f, TOM),
            AUDIENCE,
            TOM,
            json!({"channel": "work"}),
            Duration::from_secs(ttl),
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn ticket_verifies_with_jwks_and_persists_registered_and_custom_claims() {
    let f = configured().await;
    let issued = issue(&f, 60).await;
    let jwks = f.identity.tickets().jwks();
    let document = serde_json::to_value(&jwks).unwrap();
    assert_eq!(document["keys"].as_array().unwrap().len(), 1);
    let public = &document["keys"][0];
    let expected_kid =
        format!("{:x}", Sha256::digest(key(7).verifying_key().as_bytes()))[..16].to_owned();
    assert_eq!(
        public,
        &json!({
            "kty": "OKP", "crv": "Ed25519", "x": URL_SAFE_NO_PAD.encode(key(7).verifying_key().as_bytes()),
            "kid": expected_kid, "alg": "EdDSA", "use": "sig"
        })
    );
    let header = decode_header(&issued.ticket).unwrap();
    assert_eq!(header.alg, Algorithm::EdDSA);
    assert_eq!(header.typ.as_deref(), Some("JWT"));
    assert_eq!(header.kid.as_deref(), Some(expected_kid.as_str()));
    let decoding = DecodingKey::from_ed_components(public["x"].as_str().unwrap()).unwrap();
    let mut validation = Validation::new(Algorithm::EdDSA);
    validation.set_audience(&[AUDIENCE]);
    validation.set_issuer(&[f.identity.config().public_origin.as_str()]);
    // The fixture clock is intentionally independent of wall time; check expiry below.
    validation.validate_exp = false;
    let claims = decode::<Value>(&issued.ticket, &decoding, &validation)
        .unwrap()
        .claims;
    assert_eq!(claims["iss"], f.identity.config().public_origin.as_str());
    assert_eq!(claims["aud"], AUDIENCE);
    assert_eq!(claims["sub"], TOM.to_string());
    assert_eq!(claims["jti"], issued.jti.to_string());
    assert_eq!(issued.jti.get_version_num(), 7);
    assert_eq!(claims["channel"], "work");
    assert_eq!(claims["iat"], f.clock.now().as_jiff().as_second());
    assert_eq!(claims["exp"], issued.expires_at.as_jiff().as_second());
    assert_eq!(
        claims["exp"].as_i64().unwrap() - claims["iat"].as_i64().unwrap(),
        60
    );
    let row: (String, Uuid, Timestamp, Timestamp, Option<Timestamp>) = sqlx::query_as(
        "SELECT audience, subject, issued_at, expires_at, consumed_at FROM identity.ticket WHERE jti = $1",
    ).bind(issued.jti).fetch_one(f.test.admin()).await.unwrap();
    assert_eq!(
        row,
        (
            AUDIENCE.to_owned(),
            TOM.as_uuid(),
            f.clock.now(),
            issued.expires_at,
            None
        )
    );
}

#[tokio::test]
async fn tickets_refuse_invalid_ttls_and_registered_claim_overrides_without_writing() {
    let f = configured().await;
    let cx = member_cx(&f, TOM);
    for ttl in [
        Duration::ZERO,
        Duration::from_millis(999),
        Duration::from_secs(61),
    ] {
        assert!(matches!(
            f.identity
                .tickets()
                .issue(&cx, AUDIENCE, TOM, json!({}), ttl)
                .await,
            Err(TicketError::InvalidTtl)
        ));
    }
    for name in ["iss", "aud", "sub", "jti", "iat", "exp"] {
        let claims = Value::Object(serde_json::Map::from_iter([(
            name.to_owned(),
            json!("override"),
        )]));
        assert!(
            matches!(
                f.identity
                    .tickets()
                    .issue(&cx, AUDIENCE, TOM, claims, Duration::from_secs(60))
                    .await,
                Err(TicketError::InvalidClaims)
            ),
            "{name}"
        );
    }
    for claims in [Value::Null, json!([]), json!("text")] {
        assert!(matches!(
            f.identity
                .tickets()
                .issue(&cx, AUDIENCE, TOM, claims, Duration::from_secs(60))
                .await,
            Err(TicketError::InvalidClaims)
        ));
    }
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM identity.ticket")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(count, 0);
    assert_eq!(
        issue(&f, 1).await.expires_at.as_jiff().as_second() - f.clock.now().as_jiff().as_second(),
        1
    );
}

#[tokio::test]
async fn tickets_consume_once_and_classify_replay_expiry_and_unknown() {
    let f = configured().await;
    let issued = issue(&f, 60).await;
    let consumed = f
        .identity
        .tickets()
        .consume(&system(&f), issued.jti)
        .await
        .unwrap();
    assert_eq!(consumed.audience, AUDIENCE);
    assert_eq!(consumed.subject, TOM);
    assert!(matches!(
        f.identity.tickets().consume(&system(&f), issued.jti).await,
        Err(TicketError::AlreadyUsed)
    ));
    let expired = issue(&f, 1).await;
    advance(&f, 1);
    assert!(matches!(
        f.identity.tickets().consume(&system(&f), expired.jti).await,
        Err(TicketError::Expired)
    ));
    // A used ticket remains classified as used even after its expiry.
    advance(&f, 60);
    assert!(matches!(
        f.identity.tickets().consume(&system(&f), issued.jti).await,
        Err(TicketError::AlreadyUsed)
    ));
    assert!(matches!(
        f.identity
            .tickets()
            .consume(&system(&f), Uuid::now_v7())
            .await,
        Err(TicketError::NotFound)
    ));
}

#[tokio::test]
async fn ten_concurrent_ticket_consumers_have_exactly_one_winner() {
    let f = configured().await;
    let issued = issue(&f, 60).await;
    let barrier = Arc::new(tokio::sync::Barrier::new(10));
    let mut tasks = tokio::task::JoinSet::new();
    for _ in 0..10 {
        let identity = f.identity.clone();
        let cx = system(&f);
        let barrier = barrier.clone();
        tasks.spawn(async move {
            barrier.wait().await;
            identity.tickets().consume(&cx, issued.jti).await
        });
    }
    let (mut won, mut used) = (0, 0);
    while let Some(result) = tasks.join_next().await {
        match result.unwrap() {
            Ok(_) => won += 1,
            Err(TicketError::AlreadyUsed) => used += 1,
            other => panic!("unexpected consume result: {other:?}"),
        }
    }
    assert_eq!((won, used), (1, 9));
}

#[tokio::test]
async fn ticket_prune_keeps_live_recent_and_exactly_one_day_expired_rows() {
    let f = configured().await;
    let old = issue(&f, 1).await;
    f.identity
        .tickets()
        .consume(&system(&f), old.jti)
        .await
        .unwrap();
    advance(&f, 2);
    let boundary = issue(&f, 1).await;
    advance(&f, 86_400);
    let recent = issue(&f, 1).await;
    advance(&f, 1);
    let live = issue(&f, 60).await;
    let report = f.identity.prune_tokens(&system(&f)).await.unwrap();
    assert_eq!(report.tickets, 1);
    let remaining: Vec<Uuid> = sqlx::query_scalar("SELECT jti FROM identity.ticket")
        .fetch_all(f.test.admin())
        .await
        .unwrap();
    assert!(!remaining.contains(&old.jti));
    for kept in [boundary.jti, recent.jti, live.jti] {
        assert!(remaining.contains(&kept));
    }
    assert_eq!(
        f.identity.prune_tokens(&system(&f)).await.unwrap().tickets,
        0
    );
}

#[tokio::test]
async fn development_tickets_generate_a_shared_ephemeral_key() {
    let f = fixture().await;
    f.identity.seed_users(&seeds()).await.unwrap();
    let issued = issue(&f, 1).await;
    let public = serde_json::to_value(f.identity.clone().tickets().jwks()).unwrap();
    assert_eq!(public["keys"].as_array().unwrap().len(), 1);
    assert_eq!(
        decode_header(&issued.ticket).unwrap().kid.as_deref(),
        public["keys"][0]["kid"].as_str()
    );
    let decoding =
        DecodingKey::from_ed_components(public["keys"][0]["x"].as_str().unwrap()).unwrap();
    let mut validation = Validation::new(Algorithm::EdDSA);
    validation.set_audience(&[AUDIENCE]);
    validation.validate_exp = false;
    decode::<Value>(&issued.ticket, &decoding, &validation).unwrap();
}

#[tokio::test]
async fn production_tickets_without_a_signing_key_are_unavailable_and_jwks_empty() {
    let f = configured().await;
    for environment in ["production", "staging"] {
        let mut env = support::dev_env();
        env.env_name = environment.to_owned();
        let mut config = support::https_config();
        // Previous keys alone must not enable issuing tickets or a JWKS without a current key.
        config.tickets.previous_keys = vec![
            key(9)
                .verifying_key()
                .to_public_key_pem(Default::default())
                .unwrap(),
        ];
        let identity = Identity::new(
            IdentityDeps {
                db: f.test.db().clone(),
                clock: f.clock.clone(),
                sink: f.sink.clone(),
                membership: vec![],
            },
            config,
            &env,
        )
        .unwrap();
        assert!(matches!(
            identity
                .tickets()
                .issue(
                    &system(&f),
                    AUDIENCE,
                    TOM,
                    json!({}),
                    Duration::from_secs(60)
                )
                .await,
            Err(TicketError::Unavailable)
        ));
        assert_eq!(
            serde_json::to_value(identity.tickets().jwks()).unwrap(),
            json!({"keys": []})
        );
    }
}

#[tokio::test]
async fn ticket_previous_public_keys_are_published_after_current_and_never_sign() {
    let mut config = base_config();
    config.tickets.signing_key = Some(Secret::new(pem(7)));
    config.tickets.previous_keys = vec![
        key(9)
            .verifying_key()
            .to_public_key_pem(Default::default())
            .unwrap(),
    ];
    let f = fixture_with(config, vec![]).await;
    f.identity.seed_users(&seeds()).await.unwrap();
    let keys = serde_json::to_value(f.identity.tickets().jwks()).unwrap();
    assert_eq!(keys["keys"].as_array().unwrap().len(), 2);
    assert_eq!(
        keys["keys"][0]["x"],
        URL_SAFE_NO_PAD.encode(key(7).verifying_key().as_bytes())
    );
    assert_eq!(
        keys["keys"][1]["x"],
        URL_SAFE_NO_PAD.encode(key(9).verifying_key().as_bytes())
    );
    let issued = issue(&f, 60).await;
    assert_eq!(
        decode_header(&issued.ticket).unwrap().kid.as_deref(),
        keys["keys"][0]["kid"].as_str()
    );
    let previous = DecodingKey::from_ed_components(keys["keys"][1]["x"].as_str().unwrap()).unwrap();
    let mut validation = Validation::new(Algorithm::EdDSA);
    validation.set_audience(&[AUDIENCE]);
    validation.validate_exp = false;
    assert!(decode::<Value>(&issued.ticket, &previous, &validation).is_err());
}

#[tokio::test]
async fn tickets_redact_key_material_and_issued_credentials_from_debug_and_audit() {
    let f = configured().await;
    let issued = issue(&f, 60).await;
    f.identity
        .tickets()
        .consume(&system(&f), issued.jti)
        .await
        .unwrap();
    let debug = format!(
        "{:?} {:?} {:?} {:?}",
        f.identity.config(),
        f.identity,
        f.identity.tickets(),
        issued
    );
    assert!(!debug.contains(&pem(7)));
    assert!(!debug.contains("BEGIN PRIVATE KEY"));
    assert!(!debug.contains(&issued.ticket));
    assert!(debug.contains("redacted"));
    let events = f.sink.events();
    assert!(
        events
            .iter()
            .any(|e| matches!(e, IdentityEvent::TicketIssued { jti, .. } if *jti == issued.jti))
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, IdentityEvent::TicketConsumed { jti, .. } if *jti == issued.jti))
    );
    assert!(!format!("{events:?}").contains(&issued.ticket));
}

#[tokio::test]
async fn ticket_key_configuration_errors_are_redacted_and_never_fall_back() {
    let f = configured().await;
    for previous in [false, true] {
        let mut config = base_config();
        if previous {
            config.tickets.previous_keys = vec![pem(9)]; // a private key is never a previous key
        } else {
            config.tickets.signing_key = Some(Secret::new("fictional-invalid-secret"));
        }
        let error = Identity::new(
            IdentityDeps {
                db: f.test.db().clone(),
                clock: f.clock.clone(),
                sink: f.sink.clone(),
                membership: vec![],
            },
            config,
            &support::dev_env(),
        )
        .unwrap_err();
        assert!(matches!(error, IdentityError::Config(_)));
        assert!(!format!("{error:?}").contains("fictional-invalid-secret"));
        assert!(!format!("{error:?}").contains("BEGIN PRIVATE KEY"));
    }
}

#[tokio::test]
async fn ticket_writes_roll_back_when_the_audit_sink_fails() {
    let f = configured().await;
    let failing = support::with_sink(&f, f.test.db(), Arc::new(support::FailingSink));
    assert!(
        failing
            .tickets()
            .issue(
                &member_cx(&f, TOM),
                AUDIENCE,
                TOM,
                json!({}),
                Duration::from_secs(60)
            )
            .await
            .is_err()
    );
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM identity.ticket")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(count, 0);
    let issued = issue(&f, 60).await;
    assert!(
        failing
            .tickets()
            .consume(&system(&f), issued.jti)
            .await
            .is_err()
    );
    f.identity
        .tickets()
        .consume(&system(&f), issued.jti)
        .await
        .unwrap();
}
