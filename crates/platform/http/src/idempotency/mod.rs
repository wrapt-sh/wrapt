//! Idempotency keys (plan D10, ADR-0004).
//!
//! A `POST` or `PATCH` with an `Idempotency-Key` executes once per credential and key for 24
//! hours; a retry with the same request gets the stored outcome. The layer lives in
//! [`layer`], the `api.idempotency` table access in [`store`].
//!
//! # Replays are guarded
//!
//! A stored response may hold entity content, so a replay must not outlive the caller's access
//! to it. A replay needs, in order: the same access fingerprint as when the key was claimed;
//! then, when the stored response declared resources, a [`ReplayGuard`] that authorizes every
//! one of them for the current caller. With no guard, a refusal or an error the replay is a
//! `409 conflict` that carries `completed_status` and nothing of the stored response. A 2xx
//! JSON body that declared no resources is never replayed with content.

use std::convert::Infallible;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use axum::extract::FromRequestParts;
use axum::http::HeaderMap;
use axum::http::request::Parts;
use uuid::Uuid;
use wrapt_core::auth::Authenticated;
use wrapt_core::time::Timestamp;
use wrapt_db::{Db, DbError};

use crate::error::ApiError;

pub(crate) mod layer;
pub mod privacy;
pub(crate) mod store;

/// The request header carrying the key.
pub(crate) const HEADER: &str = "idempotency-key";

/// The longest key.
const MAX_KEY_LEN: usize = 64;

/// What a stored outcome says about itself, given to a [`ReplayGuard`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredOutcome {
    /// The request method of the original request.
    pub method: String,
    /// The path of the original request (the public path, without the query string).
    pub path: String,
    /// The status of the stored response.
    pub status: u16,
    /// The entities whose content the stored response carries.
    pub resource_ids: Vec<Uuid>,
}

/// Decides whether a stored response may be replayed to the current caller.
///
/// Asked only after the caller's access fingerprint matched the one stored with the key, and
/// only for responses that declared resources. It must authorize **every** entry of
/// [`StoredOutcome::resource_ids`] for `current` (visibility can narrow without the
/// fingerprint changing). Returning `Ok(false)` or an error refuses the replay; the client gets
/// `409 conflict` and reads the resource instead.
pub trait ReplayGuard: Send + Sync + 'static {
    /// Whether `current` may see the content of `stored` now.
    fn may_replay<'a>(
        &'a self,
        current: &'a Authenticated,
        stored: &'a StoredOutcome,
    ) -> Pin<Box<dyn Future<Output = Result<bool, ApiError>> + Send + 'a>>;
}

/// A response extension: the handler's body must never be stored.
///
/// A handler that returns a secret exactly once (a newly created access token) inserts this into
/// its response's extensions. The idempotency layer then completes the key with the status and
/// the kept headers only (`omitted: true`, no body), as it does for a non-JSON body, so the
/// secret never reaches `api.idempotency`. The caller still gets the full response; a retry with
/// the same key gets `409 conflict` carrying `completed_status` and no body content (an omitted
/// 2xx body is never replayed), and the handler does not run again.
///
/// ```ignore
/// let mut response = (StatusCode::CREATED, Json(created)).into_response();
/// response.extensions_mut().insert(OmitStoredBody);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct OmitStoredBody;

/// Decides, before an idempotency key is claimed, whether a request may be served at all.
///
/// A request whose route guard would refuse it for a reason that does not depend on the request
/// body (a caller that came over another runner's link, say) must not replay a stored outcome of
/// the caller's own earlier request, and must not claim a key. The idempotency layer awaits
/// [`ClaimAdmission`] right after it has read a valid key and before it reads the body or claims
/// the key: `Some(response)` is returned as it is and nothing is claimed or stored.
pub trait ClaimAdmitter: Send + Sync + 'static {
    /// `None` to go on, or the refusal to return. `caller` is the authenticated caller;
    /// `extensions` are the request's own extensions (what a transport put there).
    fn admit<'a>(
        &'a self,
        caller: &'a Authenticated,
        extensions: &'a axum::http::Extensions,
    ) -> Pin<Box<dyn Future<Output = Option<axum::response::Response>> + Send + 'a>>;
}

/// A request extension: the [`ClaimAdmitter`] the idempotency layer awaits before it claims a key.
/// Only a transport inserts it (the runner link hub); a request without it pays nothing.
#[derive(Clone)]
pub struct ClaimAdmission(pub Arc<dyn ClaimAdmitter>);

impl ClaimAdmission {
    /// Wraps `admitter`.
    #[must_use]
    pub fn new(admitter: Arc<dyn ClaimAdmitter>) -> Self {
        Self(admitter)
    }
}

/// A response extension: the request was refused before its handler ran (a guard's refusal).
///
/// The idempotency layer releases the key for such a response, as for a 5xx, instead of storing
/// the refusal, so a retry with the same key runs once the reason is gone (the caller's clock was
/// set right, the request came over its own link).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct NotAdmitted;

/// A response extension: this is the answer to an earlier request with the same key, which the
/// handler's side has kept.
///
/// The key was free here, because the first answer never arrived. The layer stores the answer and
/// gives it to the caller by the rules of a replay.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct KeptAnswer;

/// The storage and the optional guard a context was given.
#[derive(Clone)]
pub(crate) struct IdempotencyState {
    pub(crate) db: Db,
    pub(crate) guard: Option<Arc<dyn ReplayGuard>>,
}

/// Deletes up to `batch` rows whose `expires_at` is at or before `now`; returns how many went.
///
/// Scheduling is the job runner's (KR6/KR10); call it until it returns less than `batch`.
///
/// # Errors
/// The database's error.
pub async fn purge_expired(db: &Db, now: Timestamp, batch: u32) -> Result<u64, DbError> {
    store::purge_expired(db, now, batch).await
}

/// The `Idempotency-Key` of the request, for handlers that echo it as `client_key`
/// (ADR-0005, ADR-0006). `None` when absent or not a valid key (the layer already refused a
/// malformed key before the handler ran).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdempotencyKey(pub Option<String>);

impl<S: Send + Sync> FromRequestParts<S> for IdempotencyKey {
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        Ok(Self(
            read_key(&parts.headers)
                .ok()
                .flatten()
                .map(ToOwned::to_owned),
        ))
    }
}

/// A key is 1 to 64 visible ASCII characters (no spaces).
fn valid_key(key: &str) -> bool {
    (1..=MAX_KEY_LEN).contains(&key.len()) && key.bytes().all(|b| (0x21..=0x7e).contains(&b))
}

/// The key header: `Ok(None)` when absent, `Err` when present but not exactly one valid key.
pub(crate) fn read_key(headers: &HeaderMap) -> Result<Option<&str>, ()> {
    let mut values = headers.get_all(HEADER).iter();
    let Some(first) = values.next() else {
        return Ok(None);
    };
    if values.next().is_some() {
        return Err(());
    }
    match first.to_str() {
        Ok(key) if valid_key(key) => Ok(Some(key)),
        _ => Err(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    #[rstest]
    #[case("a", true)]
    #[case("01J9ZZZZZZZZZZZZZZZZZZZZZZ", true)]
    #[case("", false)]
    #[case("has space", false)]
    #[case("caf\u{e9}", false)]
    fn key_validity(#[case] key: &str, #[case] ok: bool) {
        assert_eq!(valid_key(key), ok);
    }

    #[test]
    fn the_length_bound_is_64() {
        assert!(valid_key(&"k".repeat(64)));
        assert!(!valid_key(&"k".repeat(65)));
    }

    #[test]
    fn two_key_headers_are_refused() {
        let mut headers = HeaderMap::new();
        headers.append(HEADER, "a".parse().unwrap());
        headers.append(HEADER, "b".parse().unwrap());
        assert!(read_key(&headers).is_err());
    }
}
