//! The guard in front of rmcp (plan D11).
//!
//! KR7's authentication layer only records what the credentials were; rejecting is the job of an
//! extractor. So the `/mcp` route runs this middleware first: anonymous and refused credentials
//! are `401` (with `WWW-Authenticate`), an unavailable authenticator is `503`, a session is
//! `403`, and a request that does not accept both `application/json` and `text/event-stream` is
//! a `400 malformed_request` problem. rmcp never runs on a refusal.

use axum::extract::{FromRequestParts, Request};
use axum::http::header::ACCEPT;
use axum::middleware::Next;
use axum::response::Response;
use wrapt_core::ErrorCode;
use wrapt_core::principal::PrincipalKind;
use wrapt_http::{ApiError, Auth};

const JSON: &str = "application/json";
const EVENT_STREAM: &str = "text/event-stream";

/// Whether `accept` lists both media types (a range such as `*/*` does not count: the transport
/// would answer `406`).
fn accepts_both(accept: &str) -> bool {
    let lists = |wanted: &str| {
        accept.split(',').any(|part| {
            part.split(';')
                .next()
                .is_some_and(|m| m.trim().eq_ignore_ascii_case(wanted))
        })
    };
    lists(JSON) && lists(EVENT_STREAM)
}

/// The middleware; see the module docs.
///
/// # Errors
/// The problem to answer with.
pub(crate) async fn guard(req: Request, next: Next) -> Result<Response, ApiError> {
    let (mut parts, body) = req.into_parts();
    let Auth(who) = Auth::from_request_parts(&mut parts, &()).await?;
    // A service-tier plugin token (PL8) is a service account with a plugin marker.
    let plugin =
        who.principal.kind == PrincipalKind::ServiceAccount && who.principal.plugin_id.is_some();
    if !plugin
        && !matches!(
            who.principal.kind,
            PrincipalKind::Pat | PrincipalKind::Agent
        )
    {
        return Err(ApiError::from_code(ErrorCode::Forbidden)
            .with_detail("Use a personal access token or an agent token for /mcp."));
    }
    let accept = parts
        .headers
        .get_all(ACCEPT)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .collect::<Vec<_>>()
        .join(",");
    if !accepts_both(&accept) {
        return Err(
            ApiError::from_code(ErrorCode::MalformedRequest).with_detail(
                "The Accept header must list both application/json and text/event-stream.",
            ),
        );
    }
    Ok(next.run(Request::from_parts(parts, body)).await)
}

#[cfg(test)]
mod tests {
    use super::accepts_both;

    #[test]
    fn accept_needs_both_types() {
        assert!(accepts_both("application/json, text/event-stream"));
        assert!(accepts_both("text/event-stream;q=0.9,Application/JSON"));
        assert!(!accepts_both("application/json"));
        assert!(!accepts_both("text/event-stream"));
        assert!(!accepts_both("*/*"));
        assert!(!accepts_both(""));
        assert!(!accepts_both("application/jsonx, text/event-stream"));
    }
}
