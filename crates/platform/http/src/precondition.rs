//! Preconditions and ETags (plan D9, ADR-0004 "Concurrency").
//!
//! The ETag of an entity is its [`Version`] as a strong tag, `"13"`. [`IfMatch`] reads the
//! request's `If-Match`, [`precondition`] merges it with an `expected_version` in the body,
//! [`Precondition::require_for`] applies the agent rule (428 without a specific version), and
//! [`Versioned`] writes the response with its `ETag` or answers `304` to a matching
//! `If-None-Match`.

use axum::body::Body;
use axum::extract::FromRequestParts;
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, ETAG, IF_MATCH, IF_NONE_MATCH, LOCATION};
use axum::http::request::Parts;
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use sha2::{Digest, Sha256};
use uuid::Uuid;
use wrapt_core::{Ctx, ErrorCode, Version};

use crate::auth::is_agent;
use crate::error::{ApiError, ResponseResources};

/// A parsed entity tag of `If-Match`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntityTag {
    /// `*`: any existing representation.
    Any,
    /// `"<version>"`.
    Version(Version),
}

/// The `If-Match` request header: `None` when absent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct IfMatch(pub Option<EntityTag>);

fn malformed(detail: &str) -> ApiError {
    ApiError::from_code(ErrorCode::MalformedRequest).with_detail(detail.to_owned())
}

/// The version of a strong tag that may carry a revalidation suffix, `"13-9f2c..."`: the
/// `ETag` of a [`Versioned::revalidatable`] body echoed back as `If-Match` still names version 13.
fn strong_version_or_validator(tag: &str) -> Option<Version> {
    let inner = tag.strip_prefix('"')?.strip_suffix('"')?;
    let version = inner.split_once('-').map_or(inner, |(version, hash)| {
        if hash.is_empty() || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            ""
        } else {
            version
        }
    });
    version.parse::<Version>().ok()
}

impl<S: Send + Sync> FromRequestParts<S> for IfMatch {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let mut values = parts.headers.get_all(IF_MATCH).iter();
        let Some(value) = values.next() else {
            return Ok(Self(None));
        };
        let error =
            || malformed("If-Match must be a single strong version tag such as \"12\", or *.");
        if values.next().is_some() {
            return Err(error());
        }
        let text = value.to_str().map_err(|_| error())?.trim();
        if text == "*" {
            return Ok(Self(Some(EntityTag::Any)));
        }
        strong_version_or_validator(text)
            .map(|v| Self(Some(EntityTag::Version(v))))
            .ok_or_else(error)
    }
}

/// The `If-None-Match` request header: `*` or a list of (strong or weak) quoted tags, compared
/// weakly. Unquoted items can never match and are ignored.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct IfNoneMatch {
    any: bool,
    tags: Vec<String>,
}

impl IfNoneMatch {
    /// Whether the header names `version` (or `*`).
    #[must_use]
    pub fn matches(&self, version: Version) -> bool {
        self.matches_tag(&version.to_string())
    }

    /// Whether the header names the opaque tag `tag` (the text between the quotes) or `*`.
    #[must_use]
    pub fn matches_tag(&self, tag: &str) -> bool {
        self.any || self.tags.iter().any(|t| t == tag)
    }

    fn parse(text: &str) -> Self {
        let mut out = Self::default();
        for item in text.split(',').map(str::trim) {
            if item == "*" {
                out.any = true;
            } else if let Some(tag) = item
                .strip_prefix("W/")
                .unwrap_or(item)
                .strip_prefix('"')
                .and_then(|t| t.strip_suffix('"'))
            {
                out.tags.push(tag.to_owned());
            }
        }
        out
    }
}

impl<S: Send + Sync> FromRequestParts<S> for IfNoneMatch {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let mut out = Self::default();
        for value in &parts.headers.get_all(IF_NONE_MATCH) {
            if let Ok(text) = value.to_str() {
                let one = Self::parse(text);
                out.any |= one.any;
                out.tags.extend(one.tags);
            }
        }
        Ok(out)
    }
}

/// What an update must find: the version the caller expects, if it named one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Precondition {
    expected: Option<Version>,
}

impl Precondition {
    /// The version the stored entity must have, or `None` when the caller did not name one.
    #[must_use]
    pub const fn expected(&self) -> Option<Version> {
        self.expected
    }

    /// Agents must name a specific version when overwriting (`*` does not count); people may
    /// omit it. Modules call this on overwriting operations only: ADR-0004's merge exemption is
    /// the module's decision.
    ///
    /// # Errors
    /// `428 precondition_required` for an agent without a specific version.
    pub fn require_for(&self, ctx: &Ctx) -> Result<(), ApiError> {
        if is_agent(ctx) && self.expected.is_none() {
            return Err(ApiError::from_code(ErrorCode::PreconditionRequired).with_detail(
                "Agents must send If-Match with the version they read, or expected_version in the body.",
            ));
        }
        Ok(())
    }
}

/// Merges `If-Match` with an `expected_version` from the body.
///
/// # Errors
/// `400 malformed_request` when both name different versions.
pub fn precondition(
    if_match: &IfMatch,
    expected_version: Option<Version>,
) -> Result<Precondition, ApiError> {
    let expected = match (if_match.0, expected_version) {
        (Some(EntityTag::Version(header)), Some(body)) if header != body => {
            return Err(malformed(
                "If-Match and expected_version name different versions.",
            ));
        }
        (Some(EntityTag::Version(header)), _) => Some(header),
        (_, body) => body,
    };
    Ok(Precondition { expected })
}

/// A body with the entity's version as its `ETag`.
#[derive(Debug, Clone)]
pub struct Versioned<T> {
    version: Version,
    body: T,
    resources: Vec<Uuid>,
    varies_with_access: bool,
    revalidatable: bool,
}

impl<T: Serialize> Versioned<T> {
    /// A response body at `version`.
    #[must_use]
    pub const fn new(version: Version, body: T) -> Self {
        Self {
            version,
            body,
            resources: Vec::new(),
            varies_with_access: false,
            revalidatable: false,
        }
    }

    /// Marks the body as depending on the viewer's access to entities other than this one (a
    /// referenced entity's key or title). The `ETag` stays this entity's version, which is what
    /// `If-Match` needs, but it no longer identifies the representation: [`Self::respond`]
    /// ignores `If-None-Match` and always answers `200` with the body, so a client never keeps
    /// a stale view after its access to the other entity changed.
    #[must_use]
    pub const fn varies_with_access(mut self) -> Self {
        self.varies_with_access = true;
        self
    }

    /// Opts a [`Self::varies_with_access`] body in to revalidation. The `ETag` becomes
    /// `"<version>-<hash>"`, where the hash is SHA-256 (first 16 bytes, hex) of the serialized
    /// body *as this viewer gets it*, so it covers every input the body varies with (the viewer's
    /// role, related entities' names, access filtering) without listing them: when any of them
    /// changes the body changes and so does the tag. [`Self::respond`] then answers `304` only
    /// to that exact tag, never to the bare version, and the response carries
    /// `Cache-Control: private, no-cache` so a browser may keep it but must revalidate. The
    /// handler still authorizes and builds the body for every request, so a `304` is only ever
    /// sent to a viewer who just proved access to exactly these bytes. `If-Match` accepts the
    /// tag and reads the version from it.
    #[must_use]
    pub const fn revalidatable(mut self) -> Self {
        self.revalidatable = true;
        self
    }

    /// Declares an entity whose content the body carries (for idempotent replay authorization).
    #[must_use]
    pub fn resource(mut self, id: Uuid) -> Self {
        self.resources.push(id);
        self
    }

    fn version_etag(&self) -> HeaderValue {
        HeaderValue::from_str(&format!("\"{}\"", self.version))
            .unwrap_or_else(|_| HeaderValue::from_static("\"0\""))
    }

    /// The serialized body and the tag that identifies exactly these bytes, for a
    /// revalidatable response.
    fn validated(&self) -> Option<(Vec<u8>, String)> {
        let bytes = serde_json::to_vec(&self.body).ok()?;
        let digest = Sha256::digest(&bytes);
        let hash: String = digest[..16].iter().map(|b| format!("{b:02x}")).collect();
        Some((bytes, format!("{}-{hash}", self.version)))
    }

    fn finish(&self, mut response: Response, etag: HeaderValue) -> Response {
        response.headers_mut().insert(ETAG, etag);
        if self.revalidatable {
            response
                .headers_mut()
                .insert(CACHE_CONTROL, HeaderValue::from_static("private, no-cache"));
        }
        if !self.resources.is_empty() {
            response
                .extensions_mut()
                .insert(ResponseResources(self.resources.clone()));
        }
        response
    }

    fn json(&self, status: StatusCode, validated: Option<(Vec<u8>, String)>) -> Response {
        let (mut response, etag) = match validated {
            Some((bytes, tag)) => {
                let mut response = Response::new(Body::from(bytes));
                response
                    .headers_mut()
                    .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
                let etag = HeaderValue::from_str(&format!("\"{tag}\""))
                    .unwrap_or_else(|_| self.version_etag());
                (response, etag)
            }
            None => match axum::Json(&self.body).into_response() {
                ok if ok.status() == StatusCode::OK => (ok, self.version_etag()),
                _ => return ApiError::from_code(ErrorCode::Internal).into_response(),
            },
        };
        *response.status_mut() = status;
        self.finish(response, etag)
    }

    /// `200` with the `ETag` and the body, or `304` with the `ETag` and no body when
    /// `if_none_match` names this representation: the version for a plain body, the
    /// body-hash tag for a [`Self::revalidatable`] one. Never `304` after
    /// [`Self::varies_with_access`] alone.
    #[must_use]
    pub fn respond(self, if_none_match: &IfNoneMatch) -> Response {
        if self.revalidatable {
            let Some((bytes, tag)) = self.validated() else {
                return ApiError::from_code(ErrorCode::Internal).into_response();
            };
            if if_none_match.matches_tag(&tag) {
                let etag = HeaderValue::from_str(&format!("\"{tag}\""))
                    .unwrap_or_else(|_| self.version_etag());
                let mut response = Response::new(Body::empty());
                *response.status_mut() = StatusCode::NOT_MODIFIED;
                return self.finish(response, etag);
            }
            return self.json(StatusCode::OK, Some((bytes, tag)));
        }
        if !self.varies_with_access && if_none_match.matches(self.version) {
            let mut response = Response::new(Body::empty());
            *response.status_mut() = StatusCode::NOT_MODIFIED;
            response.headers_mut().insert(ETAG, self.version_etag());
            return response;
        }
        self.json(StatusCode::OK, None)
    }

    /// `201` with `Location`, the `ETag` and the body.
    #[must_use]
    pub fn created(self, location: impl AsRef<str>) -> Response {
        let mut response = self.json(StatusCode::CREATED, None);
        if let Ok(value) = HeaderValue::from_str(location.as_ref()) {
            response.headers_mut().insert(LOCATION, value);
        }
        response
    }
}

impl<T: Serialize> IntoResponse for Versioned<T> {
    fn into_response(self) -> Response {
        self.respond(&IfNoneMatch::default())
    }
}
