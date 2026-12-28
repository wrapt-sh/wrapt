//! The signed consent policy (plan DT3 D13, ADR-0068 "Who may set an identifier", ADR-0071 "As
//! implemented (DT9)"): a compact JWS with the header `{"alg":"EdDSA","kid"}` over
//! `{version, issued_at, expires_at, default_mode, modes, consent_cookie}` (Unix seconds, 24 h
//! expiry). The edge signs it; [`verify_policy`] is the verifier the SDKs implement too (the
//! conformance vectors of DT9 run against it).

use std::collections::{BTreeMap, HashMap};
use std::sync::{Mutex, PoisonError};

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use ed25519_dalek::{Signature, Signer as _, SigningKey, Verifier as _, VerifyingKey};
use jiff::Timestamp;
use rand::RngCore as _;
use serde::Serialize;
use serde_json::{Map, Value, json};
use wrapt_analytics_api::SnapshotConsentPolicy;

use crate::consent::country_mode;

/// How long a signed policy is valid, seconds.
pub const POLICY_LIFETIME_SECS: i64 = 24 * 3600;
/// A signed policy is reused for this long before it is signed again, seconds.
pub const RESIGN_AFTER_SECS: i64 = 600;
/// The consent mirror cookie the policy names.
pub const CONSENT_COOKIE_NAME: &str = "_hx_consent";

const MODES: [&str; 3] = ["consent_required", "exempt_measurement", "full"];

/// A key problem.
#[derive(Debug, thiserror::Error)]
pub enum PolicyKeyError {
    /// The seed is not 32 bytes of base64.
    #[error("the policy signing key must be 32 bytes, base64 encoded")]
    BadSeed,
}

/// A new signing seed (standard base64) and its public key (base64url, the form of the SDK
/// keyrings).
#[must_use]
pub fn generate_keypair() -> (String, String) {
    let mut seed = [0_u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut seed);
    let key = SigningKey::from_bytes(&seed);
    (
        STANDARD.encode(seed),
        URL_SAFE_NO_PAD.encode(key.verifying_key().as_bytes()),
    )
}

/// The edge's signer with its short-lived cache.
pub struct PolicySigner {
    key: SigningKey,
    kid: String,
    cache: Mutex<HashMap<(u16, u32), (i64, String)>>,
}

impl std::fmt::Debug for PolicySigner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PolicySigner")
            .field("kid", &self.kid)
            .finish_non_exhaustive()
    }
}

impl PolicySigner {
    /// A signer for the base64 `seed` (standard or URL-safe alphabet) and key id `kid`.
    ///
    /// # Errors
    /// [`PolicyKeyError::BadSeed`] when the seed is not 32 bytes of base64.
    pub fn from_seed(seed: &str, kid: &str) -> Result<Self, PolicyKeyError> {
        let seed = seed.trim();
        let bytes = STANDARD
            .decode(seed)
            .or_else(|_| URL_SAFE_NO_PAD.decode(seed.trim_end_matches('=')))
            .map_err(|_| PolicyKeyError::BadSeed)?;
        let bytes: [u8; 32] = bytes.try_into().map_err(|_| PolicyKeyError::BadSeed)?;
        Ok(Self {
            key: SigningKey::from_bytes(&bytes),
            kid: kid.to_owned(),
            cache: Mutex::new(HashMap::new()),
        })
    }

    /// The `kid` the header carries.
    #[must_use]
    pub fn key_id(&self) -> &str {
        &self.kid
    }

    /// The public key, base64url.
    #[must_use]
    pub fn public_key(&self) -> String {
        URL_SAFE_NO_PAD.encode(self.key.verifying_key().as_bytes())
    }

    /// The signed policy of a property: reused until [`RESIGN_AFTER_SECS`] after it was issued,
    /// then signed again with a new `issued_at`. Subdivision entries (`US-CA`) stay out of the
    /// document, because the SDK verifiers accept two-letter country keys only. The SDKs cannot
    /// tell a subdivision, so its country gets the strictest mode it could have
    /// ([`country_mode`]); the edge itself resolves subdivisions when it enforces the policy.
    #[must_use]
    pub fn token(
        &self,
        property_id: u16,
        policy: &SnapshotConsentPolicy,
        now: Timestamp,
    ) -> String {
        let now = now.as_second();
        let mut cache = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        let slot = (property_id, policy.version);
        if let Some((issued, token)) = cache.get(&slot)
            && now - *issued < RESIGN_AFTER_SECS
            && now >= *issued
        {
            return token.clone();
        }
        let token = self.sign(policy, now);
        cache.insert(slot, (now, token.clone()));
        token
    }

    fn sign(&self, policy: &SnapshotConsentPolicy, issued_at: i64) -> String {
        let modes: BTreeMap<&str, &str> = policy
            .modes
            .keys()
            .map(|key| {
                key.split_once('-')
                    .map_or(key.as_str(), |(country, _)| country)
            })
            .filter(|country| country.len() == 2)
            .map(|country| (country, country_mode(policy, country).as_str()))
            .collect();
        let header = json!({"alg": "EdDSA", "kid": self.kid});
        let payload = PolicyPayload {
            version: policy.version,
            issued_at,
            expires_at: issued_at + POLICY_LIFETIME_SECS,
            default_mode: policy.default_mode.as_str(),
            modes,
            consent_cookie: CONSENT_COOKIE_NAME,
        };
        let signing_input = format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(header.to_string()),
            URL_SAFE_NO_PAD.encode(serde_json::to_vec(&payload).unwrap_or_default())
        );
        let signature = self.key.sign(signing_input.as_bytes());
        format!(
            "{signing_input}.{}",
            URL_SAFE_NO_PAD.encode(signature.to_bytes())
        )
    }
}

#[derive(Serialize)]
struct PolicyPayload<'a> {
    version: u32,
    issued_at: i64,
    expires_at: i64,
    default_mode: &'a str,
    modes: BTreeMap<&'a str, &'a str>,
    consent_cookie: &'a str,
}

/// A verified policy document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PolicyDocument {
    /// The policy version.
    pub version: u64,
    /// When it was signed, Unix seconds.
    pub issued_at: i64,
    /// When it stops being valid, Unix seconds.
    pub expires_at: i64,
    /// The mode of a country no entry covers.
    pub default_mode: String,
    /// Modes by two-letter country code.
    pub modes: BTreeMap<String, String>,
    /// The consent mirror cookie.
    pub consent_cookie: String,
}

/// Why a policy is refused (the reasons of the conformance vectors).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolicyFailure {
    /// The signature does not verify.
    Signature,
    /// The `kid` is missing or not in the keyring.
    Kid,
    /// The `alg` is not `EdDSA`.
    Alg,
    /// `expires_at` is not after now.
    Expired,
    /// The structure, an encoding or the payload shape is wrong.
    Format,
}

impl PolicyFailure {
    /// The vector's reason name.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Signature => "signature",
            Self::Kid => "kid",
            Self::Alg => "alg",
            Self::Expired => "expired",
            Self::Format => "format",
        }
    }
}

fn is_b64url(segment: &str) -> bool {
    segment
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn decode_json(segment: &str) -> Option<Value> {
    let bytes = URL_SAFE_NO_PAD.decode(segment).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// A JSON number that is an integer (`1.0` counts, as it does in JavaScript).
fn integer(value: &Value) -> Option<i64> {
    if let Some(n) = value.as_i64() {
        return Some(n);
    }
    let f = value.as_f64()?;
    #[allow(clippy::cast_possible_truncation)]
    (f.fract() == 0.0 && f.abs() < 9.0e15).then_some(f as i64)
}

fn is_country(code: &str) -> bool {
    code.len() == 2 && code.bytes().all(|b| b.is_ascii_uppercase())
}

fn shape(payload: &Value) -> Option<PolicyDocument> {
    let object: &Map<String, Value> = payload.as_object()?;
    let version = integer(object.get("version")?).filter(|v| *v >= 0)?;
    let issued_at = integer(object.get("issued_at")?)?;
    let expires_at = integer(object.get("expires_at")?)?;
    let default_mode = object.get("default_mode")?.as_str()?;
    if !MODES.contains(&default_mode) {
        return None;
    }
    let mut modes = BTreeMap::new();
    for (code, mode) in object.get("modes")?.as_object()? {
        let mode = mode.as_str()?;
        if !is_country(code) || !MODES.contains(&mode) {
            return None;
        }
        modes.insert(code.clone(), mode.to_owned());
    }
    let consent_cookie = object.get("consent_cookie")?.as_str()?;
    if consent_cookie.is_empty() {
        return None;
    }
    Some(PolicyDocument {
        version: u64::try_from(version).ok()?,
        issued_at,
        expires_at,
        default_mode: default_mode.to_owned(),
        modes,
        consent_cookie: consent_cookie.to_owned(),
    })
}

/// Verifies a policy against a keyring (`kid` to base64url public key). The checks run in this
/// order: structure and header JSON, `alg`, `kid`, signature, payload shape, expiry.
///
/// # Errors
/// The first failed check as a [`PolicyFailure`].
pub fn verify_policy(
    token: &str,
    keys: &BTreeMap<String, String>,
    now_secs: i64,
) -> Result<PolicyDocument, PolicyFailure> {
    let parts: Vec<&str> = token.split('.').collect();
    if parts.len() != 3 || !parts.iter().all(|p| is_b64url(p)) {
        return Err(PolicyFailure::Format);
    }
    let header = decode_json(parts[0])
        .filter(Value::is_object)
        .ok_or(PolicyFailure::Format)?;
    if header.get("alg").and_then(Value::as_str) != Some("EdDSA") {
        return Err(PolicyFailure::Alg);
    }
    let public = header
        .get("kid")
        .and_then(Value::as_str)
        .and_then(|kid| keys.get(kid))
        .ok_or(PolicyFailure::Kid)?;
    let signing_input = format!("{}.{}", parts[0], parts[1]);
    let good = (|| {
        let key: [u8; 32] = URL_SAFE_NO_PAD.decode(public).ok()?.try_into().ok()?;
        let key = VerifyingKey::from_bytes(&key).ok()?;
        let signature: [u8; 64] = URL_SAFE_NO_PAD.decode(parts[2]).ok()?.try_into().ok()?;
        key.verify(signing_input.as_bytes(), &Signature::from_bytes(&signature))
            .ok()
    })()
    .is_some();
    if !good {
        return Err(PolicyFailure::Signature);
    }
    let policy = decode_json(parts[1])
        .as_ref()
        .and_then(shape)
        .ok_or(PolicyFailure::Format)?;
    if policy.expires_at <= now_secs {
        return Err(PolicyFailure::Expired);
    }
    Ok(policy)
}
