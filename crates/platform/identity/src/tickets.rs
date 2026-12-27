//! Single-use EdDSA gateway tickets (ADR-0009, "Tickets for gateways", lifetimes and Audit).
//!
//! Identity knows an audience and an opaque claims object, never the gateway's domain. Issuing
//! persists the registered identity and its audit event together; consuming uses one conditional
//! UPDATE, so concurrent consumers have exactly one winner. Every time comes from the caller's
//! [`Ctx`] clock, including the conditional update and the failed-consumption classification.
//! Private keys and signed credentials are redacted from Debug and never logged or audited.

use std::fmt;
use std::time::Duration;

use ed25519_dalek::pkcs8::{DecodePrivateKey, DecodePublicKey, EncodePrivateKey};
use ed25519_dalek::{SigningKey, VerifyingKey};
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::query;
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::time::Timestamp;
use wrapt_core::{Ctx, ErrorCode, HasErrorCode};
use wrapt_db::{DbError, Tx};

use crate::secrets::{b64, random, sha256};
use crate::{Identity, IdentityError, IdentityEvent, RuntimeEnv, SCHEMA, TicketsConfig};

/// An invalid ticket request, an unsuccessful consumption, or an infrastructure failure.
#[derive(Debug, thiserror::Error)]
pub enum TicketError {
    /// Ticket issuance is disabled because no signing key is configured.
    #[error("gateway tickets are unavailable")]
    Unavailable,
    /// Lifetime must be at least one second and at most sixty seconds.
    #[error("a ticket lifetime must be between 1 and 60 seconds")]
    InvalidTtl,
    /// Claims must be an object without registered claim names.
    #[error("ticket claims must be an object and must not override registered claims")]
    InvalidClaims,
    /// No ticket has this id.
    #[error("the ticket was not found")]
    NotFound,
    /// The ticket has already been consumed.
    #[error("the ticket has already been used")]
    AlreadyUsed,
    /// The ticket expired before consumption.
    #[error("the ticket has expired")]
    Expired,
    /// Signing failed; the error never carries the key or claims.
    #[error("the ticket could not be signed")]
    Signing,
    /// A database, randomness or audit failure, with identity's redacted errors.
    #[error(transparent)]
    Identity(#[from] IdentityError),
}

impl From<DbError> for TicketError {
    fn from(error: DbError) -> Self {
        IdentityError::from(error).into()
    }
}

impl From<sqlx::Error> for TicketError {
    fn from(error: sqlx::Error) -> Self {
        IdentityError::from(error).into()
    }
}

impl HasErrorCode for TicketError {
    fn error_code(&self) -> ErrorCode {
        match self {
            Self::Unavailable => ErrorCode::ServiceUnavailable,
            Self::InvalidTtl | Self::InvalidClaims => ErrorCode::MalformedRequest,
            Self::NotFound | Self::Expired => ErrorCode::NotFound,
            Self::AlreadyUsed => ErrorCode::Conflict,
            Self::Signing => ErrorCode::Internal,
            Self::Identity(error) => error.error_code(),
        }
    }
}

/// An issued credential. Only the caller receives the signed JWT.
pub struct IssuedTicket {
    /// The signed JWT; treat it as a credential until consumed or expired.
    pub ticket: String,
    /// The single-use id (UUIDv7).
    pub jti: Uuid,
    /// When consumption becomes invalid.
    pub expires_at: Timestamp,
}

impl fmt::Debug for IssuedTicket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IssuedTicket")
            .field("ticket", &"[redacted]")
            .field("jti", &self.jti)
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

/// The registered identity returned to the winning consumer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConsumedTicket {
    /// The intended gateway.
    pub audience: String,
    /// The user the ticket names.
    pub subject: UserId,
}

/// The public verification keys, current first and then the configured previous keys.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Jwks {
    /// RFC 7517 public keys, without any private key material.
    pub keys: Vec<Jwk>,
}

/// An RFC 8037 Ed25519 public verification key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Jwk {
    /// Key type (`OKP`).
    pub kty: String,
    /// Curve (`Ed25519`).
    pub crv: String,
    /// Raw public key, base64url without padding.
    pub x: String,
    /// First sixteen hex characters of SHA-256 over the raw public key.
    pub kid: String,
    /// Signature algorithm (`EdDSA`).
    pub alg: String,
    /// Key purpose (`sig`).
    #[serde(rename = "use")]
    pub use_: String,
}

impl Jwk {
    fn new(public: &VerifyingKey) -> Self {
        let digest = sha256(public.as_bytes());
        let kid = digest[..8]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        Self {
            kty: "OKP".to_owned(),
            crv: "Ed25519".to_owned(),
            x: b64(public.as_bytes()),
            kid,
            alg: "EdDSA".to_owned(),
            use_: "sig".to_owned(),
        }
    }
}

/// Loaded once at identity startup, shared by every clone of the handle.
pub(crate) struct TicketKeys {
    signing: Option<EncodingKey>,
    jwks: Jwks,
}

impl fmt::Debug for TicketKeys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TicketKeys")
            .field("signing", &self.signing.as_ref().map(|_| "[redacted]"))
            .field("published_keys", &self.jwks.keys.len())
            .finish()
    }
}

impl TicketKeys {
    pub(crate) fn load(config: &TicketsConfig, env: &RuntimeEnv) -> Result<Self, IdentityError> {
        let current = match &config.signing_key {
            Some(secret) => Some(SigningKey::from_pkcs8_pem(secret.expose()).map_err(|_| {
                IdentityError::Config(
                    "identity.tickets.signing_key must be PKCS#8 PEM Ed25519".to_owned(),
                )
            })?),
            None if env.env_name == crate::guard::DEVELOPMENT => {
                let key = SigningKey::from_bytes(&random::<32>()?);
                tracing::info!("identity: tickets use an ephemeral development key");
                Some(key)
            }
            None => None,
        };
        let previous: Vec<VerifyingKey> = config
            .previous_keys
            .iter()
            .map(|pem| {
                VerifyingKey::from_public_key_pem(pem).map_err(|_| {
                    IdentityError::Config(
                        "identity.tickets.previous_keys must contain PEM Ed25519 public keys"
                            .to_owned(),
                    )
                })
            })
            .collect::<Result<_, _>>()?;
        let Some(current) = current else {
            return Ok(Self {
                signing: None,
                jwks: Jwks::default(),
            });
        };
        let pem = current
            .to_pkcs8_pem(Default::default())
            .map_err(|_| IdentityError::Internal("the ticket signing key could not be encoded"))?;
        let signing = EncodingKey::from_ed_pem(pem.as_bytes())
            .map_err(|_| IdentityError::Internal("the ticket signing key could not be loaded"))?;
        let keys = std::iter::once(Jwk::new(&current.verifying_key()))
            .chain(previous.iter().map(Jwk::new))
            .collect();
        Ok(Self {
            signing: Some(signing),
            jwks: Jwks { keys },
        })
    }
}

/// Identity's ticket service; obtained through [`Identity::tickets`].
#[derive(Debug, Clone, Copy)]
pub struct Tickets<'a> {
    identity: &'a Identity,
}

impl Identity {
    /// The generic, single-use gateway ticket service (ADR-0009).
    #[must_use]
    pub fn tickets(&self) -> Tickets<'_> {
        Tickets { identity: self }
    }
}

impl Tickets<'_> {
    /// Signs and persists a ticket and its audit record in one transaction.
    ///
    /// The caller authorizes the gateway-specific operation before issuing. Caller claims are
    /// merged at the top level but cannot replace `iss`, `aud`, `sub`, `jti`, `iat` or `exp`.
    ///
    /// # Errors
    /// [`TicketError::InvalidTtl`], [`TicketError::InvalidClaims`],
    /// [`TicketError::Unavailable`], or a signing, database or audit failure.
    #[tracing::instrument(skip_all)]
    pub async fn issue(
        &self,
        cx: &Ctx,
        audience: &str,
        subject: UserId,
        claims: Value,
        ttl: Duration,
    ) -> Result<IssuedTicket, TicketError> {
        if !(Duration::from_secs(1)..=Duration::from_secs(60)).contains(&ttl) {
            return Err(TicketError::InvalidTtl);
        }
        let Value::Object(mut claims) = claims else {
            return Err(TicketError::InvalidClaims);
        };
        if ["iss", "aud", "sub", "jti", "iat", "exp"]
            .iter()
            .any(|name| claims.contains_key(*name))
        {
            return Err(TicketError::InvalidClaims);
        }
        let identity = self.identity;
        let keys = &identity.inner.ticket_keys;
        let signing = keys.signing.as_ref().ok_or(TicketError::Unavailable)?;
        let mut header = Header::new(Algorithm::EdDSA);
        header.kid = keys.jwks.keys.first().map(|key| key.kid.clone());
        let now = cx.now();
        let ttl_secs = i64::try_from(ttl.as_secs()).map_err(|_| TicketError::InvalidTtl)?;
        let expires_at = now
            .as_jiff()
            .checked_add(jiff::SignedDuration::from_secs(ttl_secs))
            .map(Timestamp::from_jiff)
            .map_err(|_| TicketError::InvalidTtl)?;
        let jti = Uuid::now_v7();
        let registered = json!({
            "iss": identity.config().public_origin.as_str(), "aud": audience, "sub": subject,
            "jti": jti, "iat": now.as_jiff().as_second(), "exp": expires_at.as_jiff().as_second(),
        });
        if let Value::Object(registered) = registered {
            claims.extend(registered);
        }
        let ticket =
            jsonwebtoken::encode(&header, &claims, signing).map_err(|_| TicketError::Signing)?;
        let mut tx = Tx::begin(identity.db(), SCHEMA, cx).await?;
        // No credential is issued to a person the first-run gate still holds (ADR-0109 §4).
        let pending: Option<bool> = sqlx::query_scalar(
            r#"SELECT onboarded_at IS NULL AND role IN ('admin', 'member')
               FROM identity."user" WHERE id = $1"#,
        )
        .bind(subject.as_uuid())
        .fetch_optional(&mut *tx)
        .await?;
        if pending == Some(true) {
            tx.rollback().await?;
            return Err(IdentityError::OnboardingRequired.into());
        }
        query!(
            "INSERT INTO identity.ticket (jti, audience, subject, issued_at, expires_at)
             VALUES ($1, $2, $3, $4, $5)",
            jti,
            audience,
            subject.as_uuid(),
            now,
            expires_at
        )
        .execute(&mut *tx)
        .await?;
        identity
            .sink()
            .record(
                &mut tx,
                IdentityEvent::TicketIssued {
                    jti,
                    audience: audience.to_owned(),
                    subject,
                    expires_at,
                },
            )
            .await?;
        tx.commit().await?;
        Ok(IssuedTicket {
            ticket,
            jti,
            expires_at,
        })
    }

    /// Atomically consumes a live ticket. Only one concurrent caller can succeed.
    ///
    /// # Errors
    /// [`TicketError::NotFound`], [`TicketError::AlreadyUsed`], [`TicketError::Expired`],
    /// or a database or audit failure. A used ticket is classified as used even after expiry.
    #[tracing::instrument(skip_all, fields(%jti))]
    pub async fn consume(&self, cx: &Ctx, jti: Uuid) -> Result<ConsumedTicket, TicketError> {
        let identity = self.identity;
        let now = cx.now();
        let mut tx = Tx::begin(identity.db(), SCHEMA, cx).await?;
        let row = query!(
            "UPDATE identity.ticket SET consumed_at = $2
             WHERE jti = $1 AND consumed_at IS NULL AND expires_at > $2
             RETURNING audience, subject",
            jti,
            now
        )
        .fetch_optional(&mut *tx)
        .await?;
        let Some(row) = row else {
            let row = query!(
                "SELECT consumed_at, expires_at FROM identity.ticket WHERE jti = $1",
                jti
            )
            .fetch_optional(&mut *tx)
            .await?;
            tx.rollback().await?;
            return Err(match row {
                None => TicketError::NotFound,
                Some(row) if row.consumed_at.is_some() => TicketError::AlreadyUsed,
                Some(row) if row.expires_at <= now => TicketError::Expired,
                // A row cannot become live again through this service. Fail closed if an
                // external repair changes it between the UPDATE and the classification.
                Some(_) => TicketError::NotFound,
            });
        };
        let consumed = ConsumedTicket {
            audience: row.audience,
            subject: UserId::from_uuid(row.subject),
        };
        identity
            .sink()
            .record(
                &mut tx,
                IdentityEvent::TicketConsumed {
                    jti,
                    audience: consumed.audience.clone(),
                    subject: consumed.subject,
                },
            )
            .await?;
        tx.commit().await?;
        Ok(consumed)
    }

    /// The current public key followed by previous public keys; empty when issuance is disabled.
    #[must_use]
    pub fn jwks(&self) -> Jwks {
        self.identity.inner.ticket_keys.jwks.clone()
    }
}
