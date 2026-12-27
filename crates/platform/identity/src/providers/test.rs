//! The provider Test (OS6g-3, ADR-0120 section 3): four checks of an issuer's public documents,
//! read the way the live sign-in reads them (`web::oidc`: the discovery document must deserialise
//! as `openidconnect`'s `CoreProviderMetadata`, the key set as `CoreJsonWebKeySet`, status 200, a
//! JSON content type (a key set may also be `application/jwk-set+json`), no redirect, a body of at most 1 MiB).
//!
//! The answer carries closed codes only: never a URL other than the issuer the admin typed, never
//! text from the issuer, never an error string, so the endpoint is no oracle for what a server
//! can reach beyond a coarse code. The client secret is not an input and is never read: both
//! documents are public.

use std::time::Duration;

use openidconnect::core::{
    CoreJsonWebKey, CoreJsonWebKeySet, CoreJwsSigningAlgorithm, CoreProviderMetadata,
};
use openidconnect::{JsonWebKey, SignatureVerificationError};
use reqwest::header::{ACCEPT, CONTENT_TYPE};
use serde_json::Value;
use tokio::time::Instant;
use url::Url;
use uuid::Uuid;

use crate::web::oidc::MAX_BODY;

/// How long one request to the issuer may take.
pub(crate) const REQUEST_TIMEOUT: Duration = Duration::from_secs(3);
/// How long the whole test may take; below the handler's 10 s middleware timeout, so a slow issuer
/// is an answer with a `timeout` item and never a `503`.
const DEADLINE: Duration = Duration::from_secs(7);

/// What to test.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderTestTarget {
    /// A provider of the registry.
    Provider(Uuid),
    /// An issuer not yet saved (the create form). `slug` only shapes the redirect URI shown.
    Draft {
        /// The issuer URL, validated like a new provider's.
        issuer_url: String,
        /// The slug the provider would get.
        slug: Option<String>,
    },
}

/// Which check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckId {
    /// The discovery document is served and is valid provider metadata.
    Discovery,
    /// The document names the configured issuer exactly.
    Issuer,
    /// The authorization and token endpoints are present.
    Endpoints,
    /// The keys are served and one can verify an RS256 ID token.
    Jwks,
}

impl CheckId {
    /// The wire name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Discovery => "discovery",
            Self::Issuer => "issuer",
            Self::Endpoints => "endpoints",
            Self::Jwks => "jwks",
        }
    }
}

/// How a check ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckStatus {
    /// It held.
    Pass,
    /// It did not; the check has a code.
    Fail,
    /// An earlier check it depends on failed.
    Skipped,
}

impl CheckStatus {
    /// The wire name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Fail => "fail",
            Self::Skipped => "skipped",
        }
    }
}

/// Why a check failed. Closed: nothing from the issuer is ever repeated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckCode {
    /// The issuer could not be reached.
    Unreachable,
    /// The issuer did not answer in time.
    Timeout,
    /// The document is not there (`404`).
    NotFound,
    /// Any other status, a redirect included.
    BadStatus,
    /// Not JSON, not served as JSON, or not valid provider metadata or key set.
    NotJson,
    /// More than 1 MiB.
    TooLarge,
    /// The document names another issuer.
    IssuerMismatch,
    /// No usable `authorization_endpoint`.
    MissingAuthorizationEndpoint,
    /// No usable `token_endpoint`.
    MissingTokenEndpoint,
    /// No usable `jwks_uri`.
    MissingJwksUri,
    /// The key set could not be fetched.
    JwksUnreachable,
    /// The key set has no key that can verify RS256.
    NoUsableKey,
}

impl CheckCode {
    /// The wire name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unreachable => "unreachable",
            Self::Timeout => "timeout",
            Self::NotFound => "not_found",
            Self::BadStatus => "bad_status",
            Self::NotJson => "not_json",
            Self::TooLarge => "too_large",
            Self::IssuerMismatch => "issuer_mismatch",
            Self::MissingAuthorizationEndpoint => "missing_authorization_endpoint",
            Self::MissingTokenEndpoint => "missing_token_endpoint",
            Self::MissingJwksUri => "missing_jwks_uri",
            Self::JwksUnreachable => "jwks_unreachable",
            Self::NoUsableKey => "no_usable_key",
        }
    }
}

/// One check's outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderTestCheck {
    /// Which check.
    pub id: CheckId,
    /// How it ended.
    pub status: CheckStatus,
    /// Why it failed; `None` unless `status` is `Fail`.
    pub code: Option<CheckCode>,
}

impl ProviderTestCheck {
    const fn pass(id: CheckId) -> Self {
        Self {
            id,
            status: CheckStatus::Pass,
            code: None,
        }
    }

    const fn fail(id: CheckId, code: CheckCode) -> Self {
        Self {
            id,
            status: CheckStatus::Fail,
            code: Some(code),
        }
    }

    const fn skipped(id: CheckId) -> Self {
        Self {
            id,
            status: CheckStatus::Skipped,
            code: None,
        }
    }
}

/// The answer of a test: every check, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderTestResult {
    /// Whether every check passed.
    pub ok: bool,
    /// The issuer tested, as the admin typed it or the registry holds it.
    pub issuer_url: String,
    /// The redirect URI the issuer must allow; `None` for a draft without a slug.
    pub redirect_uri: Option<String>,
    /// `discovery`, `issuer`, `endpoints`, `jwks`.
    pub checks: Vec<ProviderTestCheck>,
}

/// The codes of the failed checks, for the audit event.
pub(crate) fn failed_codes(checks: &[ProviderTestCheck]) -> Vec<&'static str> {
    checks
        .iter()
        .filter_map(|c| c.code.map(CheckCode::as_str))
        .collect()
}

/// Runs the four checks against `issuer` (the exact string the sign-in would use).
pub(crate) async fn run(client: &reqwest::Client, issuer: &str) -> Vec<ProviderTestCheck> {
    use CheckId::{Discovery, Endpoints, Issuer, Jwks};
    let deadline = Instant::now() + DEADLINE;
    let skipped_all = || {
        vec![
            ProviderTestCheck::skipped(Issuer),
            ProviderTestCheck::skipped(Endpoints),
            ProviderTestCheck::skipped(Jwks),
        ]
    };

    // 1. Discovery.
    let url = format!(
        "{}/.well-known/openid-configuration",
        issuer.trim_end_matches('/')
    );
    let body = match fetch(client, &url, deadline, DISCOVERY_TYPES).await {
        Ok(body) => body,
        Err(code) => {
            let mut out = vec![ProviderTestCheck::fail(Discovery, code)];
            out.extend(skipped_all());
            return out;
        }
    };
    let doc = match serde_json::from_slice::<Value>(&body) {
        Ok(doc) if doc.is_object() => doc,
        _ => {
            let mut out = vec![ProviderTestCheck::fail(Discovery, CheckCode::NotJson)];
            out.extend(skipped_all());
            return out;
        }
    };
    let issuer_ok = doc.get("issuer").and_then(Value::as_str) == Some(issuer);
    let authorization = absolute_url(&doc, "authorization_endpoint");
    let token = absolute_url(&doc, "token_endpoint");
    let jwks_uri = doc
        .get("jwks_uri")
        .and_then(Value::as_str)
        .filter(|u| is_http_url(u));
    // A field that is missing has its own check below; a document the sign-in refuses for any
    // other reason (a required member such as `response_types_supported`) fails here.
    let named_problem = !issuer_ok || !authorization || !token || jwks_uri.is_none();
    if !named_problem && serde_json::from_value::<CoreProviderMetadata>(doc.clone()).is_err() {
        let mut out = vec![ProviderTestCheck::fail(Discovery, CheckCode::NotJson)];
        out.extend(skipped_all());
        return out;
    }
    let mut out = vec![ProviderTestCheck::pass(Discovery)];

    // 2. Issuer.
    out.push(if issuer_ok {
        ProviderTestCheck::pass(Issuer)
    } else {
        ProviderTestCheck::fail(Issuer, CheckCode::IssuerMismatch)
    });

    // 3. Endpoints.
    out.push(if !authorization {
        ProviderTestCheck::fail(Endpoints, CheckCode::MissingAuthorizationEndpoint)
    } else if !token {
        ProviderTestCheck::fail(Endpoints, CheckCode::MissingTokenEndpoint)
    } else {
        ProviderTestCheck::pass(Endpoints)
    });

    // 4. Keys. Not fetched for a document that names another issuer: its `jwks_uri` is not the
    // configured issuer's to dictate.
    out.push(match (issuer_ok, jwks_uri) {
        (false, _) => ProviderTestCheck::skipped(Jwks),
        (true, None) => ProviderTestCheck::fail(Jwks, CheckCode::MissingJwksUri),
        (true, Some(uri)) => match jwks_check(client, uri, deadline).await {
            Ok(()) => ProviderTestCheck::pass(Jwks),
            Err(code) => ProviderTestCheck::fail(Jwks, code),
        },
    });
    out
}

async fn jwks_check(
    client: &reqwest::Client,
    uri: &str,
    deadline: Instant,
) -> Result<(), CheckCode> {
    let body = fetch(client, uri, deadline, JWKS_TYPES)
        .await
        .map_err(|code| match code {
            CheckCode::Unreachable => CheckCode::JwksUnreachable,
            other => other,
        })?;
    // The sign-in's own type must accept the set.
    serde_json::from_slice::<CoreJsonWebKeySet>(&body).map_err(|_| CheckCode::NotJson)?;
    let doc: Value = serde_json::from_slice(&body).map_err(|_| CheckCode::NotJson)?;
    let usable = doc
        .get("keys")
        .and_then(Value::as_array)
        .is_some_and(|keys| keys.iter().any(usable_key));
    if usable {
        Ok(())
    } else {
        Err(CheckCode::NoUsableKey)
    }
}

/// A key the verifier can use: RSA with its modulus and exponent, for signing, RS256 (the
/// sign-in allows no other algorithm).
fn usable_key(key: &Value) -> bool {
    let text = |name: &str| key.get(name).and_then(Value::as_str);
    text("kty") == Some("RSA")
        && text("n").is_some_and(|n| !n.is_empty())
        && text("e").is_some_and(|e| !e.is_empty())
        && key.get("use").is_none_or(|u| u.as_str() == Some("sig"))
        && key.get("alg").is_none_or(|a| a.as_str() == Some("RS256"))
        && rsa_parameters_valid(key)
}

/// Whether the live verifier accepts the key's RSA parameters: the key is read as the sign-in
/// reads it (a malformed `n` or `e` is dropped as absent) and an RS256 check of an empty
/// signature must fail as a bad signature, never as an invalid key (no `n` or `e`, a zero
/// exponent, an unusable modulus).
fn rsa_parameters_valid(key: &Value) -> bool {
    let Ok(key) = serde_json::from_value::<CoreJsonWebKey>(key.clone()) else {
        return false;
    };
    matches!(
        key.verify_signature(&CoreJwsSigningAlgorithm::RsaSsaPkcs1V15Sha256, b"", b""),
        Err(SignatureVerificationError::CryptoError(_))
    )
}

fn is_http_url(text: &str) -> bool {
    Url::parse(text).is_ok_and(|u| matches!(u.scheme(), "http" | "https") && u.has_host())
}

fn absolute_url(doc: &Value, name: &str) -> bool {
    doc.get(name)
        .and_then(Value::as_str)
        .is_some_and(is_http_url)
}

/// The content types the live sign-in accepts for the discovery document.
const DISCOVERY_TYPES: &[&str] = &["application/json"];
/// The content types it accepts for the key set.
const JWKS_TYPES: &[&str] = &["application/json", "application/jwk-set+json"];

/// One `GET` of a JSON document: status 200, one of `types` as content type (or none), at most [`MAX_BODY`] bytes, no
/// redirect (the client's policy), and never past `deadline`.
async fn fetch(
    client: &reqwest::Client,
    url: &str,
    deadline: Instant,
    types: &[&str],
) -> Result<Vec<u8>, CheckCode> {
    let attempt = async {
        let mut response = client
            .get(url)
            .header(ACCEPT, "application/json")
            .send()
            .await
            .map_err(|e| request_code(&e))?;
        let status = response.status();
        if status == reqwest::StatusCode::NOT_FOUND {
            return Err(CheckCode::NotFound);
        }
        if status != reqwest::StatusCode::OK {
            return Err(CheckCode::BadStatus);
        }
        // A missing header passes and a present one must match, like `openidconnect`'s
        // `check_content_type` in the live sign-in.
        let json = match response.headers().get(CONTENT_TYPE) {
            None => true,
            Some(value) => value
                .to_str()
                .ok()
                .and_then(|v| v.split(';').next())
                .is_some_and(|essence| {
                    types.iter().any(|t| essence.trim().eq_ignore_ascii_case(t))
                }),
        };
        if !json {
            return Err(CheckCode::NotJson);
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|e| request_code(&e))? {
            if body.len() + chunk.len() > MAX_BODY {
                return Err(CheckCode::TooLarge);
            }
            body.extend_from_slice(&chunk);
        }
        Ok(body)
    };
    match tokio::time::timeout_at(deadline, attempt).await {
        Ok(result) => result,
        Err(_) => Err(CheckCode::Timeout),
    }
}

fn request_code(error: &reqwest::Error) -> CheckCode {
    if error.is_timeout() {
        CheckCode::Timeout
    } else {
        CheckCode::Unreachable
    }
}
