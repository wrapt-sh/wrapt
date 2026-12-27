//! Single-use EdDSA tickets and a shared, rate-limited JWKS cache. Never log a ticket.

use crate::core::{CoreClient, CoreError};
use jsonwebtoken::{
    Algorithm, DecodingKey, Validation, decode, decode_header,
    jwk::{AlgorithmParameters, EllipticCurve, JwkSet},
};
use serde::Deserialize;
use std::sync::Arc;
use tokio::{
    sync::Mutex,
    time::{Duration, Instant},
};
use uuid::Uuid;
use wrapt_console_api::{ConsoleClaims, TicketKind, claims::AUDIENCE};
use wrapt_core::id::UserId;

/// A verified and consumed gateway ticket, with the authenticated user separate from claims.
#[derive(Debug, Clone)]
pub struct VerifiedTicket {
    /// Transport-specific scope and display handle.
    pub claims: ConsoleClaims,
    /// Authenticated user id.
    pub sub: UserId,
    /// Consumed single-use id.
    pub jti: Uuid,
    /// Expiration in Unix seconds.
    pub exp: u64,
}
/// Credential-free reasons a ticket was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum TicketError {
    /// Malformed JWT, bad signature, audience, expiry or kind.
    #[error("invalid gateway ticket")]
    Invalid,
    /// Unknown signing key after a bounded refresh attempt.
    #[error("unknown ticket signing key")]
    UnknownKey,
    /// Core refused consumption or could not be reached.
    #[error("ticket core: {0}")]
    Core(#[from] CoreError),
}

#[derive(Default)]
struct Cache {
    keys: Option<JwkSet>,
    unknown_refresh: Option<Instant>,
}

/// Clones share one JWKS cache and refresh lock, including unknown-key throttling.
#[derive(Clone)]
pub struct TicketVerifier {
    core: CoreClient,
    cache: Arc<Mutex<Cache>>,
}

#[derive(Deserialize)]
struct Envelope {
    sub: UserId,
    jti: Uuid,
    exp: u64,
    #[serde(flatten)]
    claims: ConsoleClaims,
}

impl TicketVerifier {
    /// Starts with an empty cache; the first ticket loads JWKS lazily.
    #[must_use]
    pub fn new(core: CoreClient) -> Self {
        Self {
            core,
            cache: Arc::new(Mutex::new(Cache::default())),
        }
    }

    async fn key(&self, kid: &str) -> Result<DecodingKey, TicketError> {
        let mut cache = self.cache.lock().await;
        let initial = cache.keys.is_none();
        if initial {
            cache.keys = Some(self.core.jwks().await?);
        }
        let has_key = cache
            .keys
            .as_ref()
            .and_then(|keys| keys.find(kid))
            .is_some();
        if !has_key {
            if initial {
                cache.unknown_refresh = Some(Instant::now());
            } else if cache
                .unknown_refresh
                .is_none_or(|last| last.elapsed() >= Duration::from_secs(30))
            {
                cache.unknown_refresh = Some(Instant::now());
                cache.keys = Some(self.core.jwks().await?);
            }
        }
        let jwk = cache
            .keys
            .as_ref()
            .and_then(|keys| keys.find(kid))
            .ok_or(TicketError::UnknownKey)?;
        if !matches!(&jwk.algorithm,AlgorithmParameters::OctetKeyPair(p) if p.curve==EllipticCurve::Ed25519)
        {
            return Err(TicketError::Invalid);
        }
        DecodingKey::from_jwk(jwk).map_err(|_| TicketError::Invalid)
    }

    /// Verifies EdDSA, audience, expiry (five-second skew) and expected transport, then consumes
    /// the signed jti. Any non-200 consumption response refuses the connection.
    /// # Errors
    /// Invalid/unknown key, invalid claims or a failed/replayed consumption.
    pub async fn verify(
        &self,
        ticket: &str,
        expected: TicketKind,
    ) -> Result<VerifiedTicket, TicketError> {
        let header = decode_header(ticket).map_err(|_| TicketError::Invalid)?;
        if header.alg != Algorithm::EdDSA {
            return Err(TicketError::Invalid);
        }
        let kid = header.kid.as_deref().ok_or(TicketError::Invalid)?;
        let key = self.key(kid).await?;
        let mut validation = Validation::new(Algorithm::EdDSA);
        validation.set_audience(&[AUDIENCE]);
        validation.leeway = 5;
        validation.set_required_spec_claims(&["aud", "exp", "sub"]);
        let envelope = decode::<Envelope>(ticket, &key, &validation)
            .map_err(|_| TicketError::Invalid)?
            .claims;
        if envelope.claims.knd != expected {
            return Err(TicketError::Invalid);
        }
        let consumed = self.core.consume_ticket(envelope.jti).await?;
        if consumed.audience != AUDIENCE || consumed.subject != envelope.sub {
            return Err(TicketError::Invalid);
        }
        Ok(VerifiedTicket {
            claims: envelope.claims,
            sub: envelope.sub,
            jti: envelope.jti,
            exp: envelope.exp,
        })
    }
}
