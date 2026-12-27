//! The move gate (OV4f, plan D2 step 1): one layer over the merged router, next to the first-run
//! gate, so it covers REST, `/auth/*`, `/mcp`, extensions and the upgrades alike.
//!
//! * In `moving` a write-class request (by [`wrapt_http::is_read_class`] on the public route
//!   template) is refused with `503 service_unavailable`, `reason: "moving"` and
//!   `Retry-After: 60`, unless it is on the allow-list: every source sign-in, sign-out and step-up
//!   flow with its inline mail (so an admin can always renew step-up and reach Cancel),
//!   the move control routes and the move protocol. The runner control plane (`/api/internal`)
//!   stays open while moving until the freeze closes internal admission, which it does only
//!   after the runners reported the teardown of the sandboxes they were stopping (OV4g5 D6); it is
//!   counted like any write. Collaboration upgrades are refused whatever their
//!   method.
//! * A write request that is not on the allow-list counts as in flight until its response body
//!   has finished, in every mode, so a freeze that begins while it runs waits for it.
//!   The count is taken before the mode is checked. Allow-listed routes are never counted: the
//!   move's own routes drive the freeze and would wait for themselves.
//! * In `moved` (between the switch and the re-exec) everything but health and the move routes
//!   answers `410 moved` with `moved_to`.
//!
//! A refusal is the freeze working as designed: the error finaliser logs it at `info`.

use axum::Router;
use axum::body::Body;
use axum::extract::{MatchedPath, Request, State};
use axum::http::{HeaderValue, Method, header};
use axum::middleware::{Next, from_fn_with_state};
use axum::response::{IntoResponse, Response};
use futures_util::StreamExt;
use wrapt_core::ErrorCode;
use wrapt_http::{ApiError, RouteTable, is_read_class};
use wrapt_relocation::mode::{InflightGuard, ModeWatcher};
use wrapt_relocation_api::Mode;

/// The collaboration sockets (Notes, Boards): refused while moving.
const COLLAB_PATHS: [&str; 2] = ["/api/v1/collab", "/api/v1/boards/collab"];

/// The `(method, template)` pairs of the sign-in, sign-out and step-up flows that stay open while
/// moving, with their delivery paths (`magic-link/request` and `step-up` mail inline).
const SIGN_IN_FLOWS: &[(&str, &str)] = &[
    ("POST", "/auth/password/sign-in"),
    ("POST", "/auth/password/step-up"),
    ("POST", "/auth/passkey/authenticate/start"),
    ("POST", "/auth/passkey/authenticate/finish"),
    ("POST", "/auth/passkey/step-up/start"),
    ("POST", "/auth/passkey/step-up/finish"),
    ("POST", "/auth/magic-link/request"),
    ("POST", "/auth/magic-link/step-up"),
    ("POST", "/auth/magic-link/confirm"),
    ("POST", "/auth/local/sign-in"),
    ("POST", "/auth/logout"),
];

#[derive(Clone)]
struct GateState {
    mode: ModeWatcher,
    routes: RouteTable,
}

/// Adds the gate to `router`. Call it on the merged router, before `layers::apply`, next to the
/// first-run gate.
pub(super) fn apply(router: Router, mode: ModeWatcher, routes: RouteTable) -> Router {
    router.layer(from_fn_with_state(GateState { mode, routes }, gate))
}

/// Whether `template` is one of the move's own routes: the admin control routes and the protocol.
fn is_move_route(template: &str) -> bool {
    template == "/api/v1/admin/move"
        || template.starts_with("/api/v1/admin/move:")
        || template.starts_with("/api/v1/admin/move/")
        || template.starts_with("/api/move/v1/")
        // The source's half of a provider test: the identity provider sends the browser back.
        || template.starts_with("/auth/move/")
}

/// Whether a write-class request on `template` stays open while moving.
fn is_allowed(method: &Method, template: &str) -> bool {
    is_move_route(template)
        || SIGN_IN_FLOWS
            .iter()
            .any(|(m, t)| method.as_str() == *m && *t == template)
}

/// The runner control plane: thread teardown reports, recording completions. Counted like any
/// write, but admitted while moving until the freeze closes internal admission.
fn is_internal(template: &str) -> bool {
    template.starts_with("/api/internal/")
}

fn refusal() -> Response {
    ApiError::from_code(ErrorCode::ServiceUnavailable)
        .with_detail("Wrapt is moving")
        .with_extension("reason", "moving")
        .with_header(header::RETRY_AFTER, HeaderValue::from_static("60"))
        .into_response()
}

fn moved(mode: &ModeWatcher) -> Response {
    let mut error =
        ApiError::from_code(ErrorCode::Moved).with_detail("Wrapt moved to another server");
    if let Some(to) = mode.moved_to() {
        error = error.with_extension("moved_to", to);
    }
    // Whether the new server confirmed and when the copy here is deleted, so the moved page can
    // say so (plan D12).
    let (delete_at, acked) = mode.moved_extra();
    if let Some(at) = delete_at {
        error = error.with_extension("fallback_delete_at", at);
    }
    error = error.with_extension("commit_acked", acked);
    error.into_response()
}

/// What the gate does with one request.
enum Verdict {
    /// Let it through uncounted.
    Pass,
    /// Refuse it: the instance is moving.
    Refuse,
    /// The instance moved: answer 410.
    Moved,
    /// A write: count it, then check the mode.
    Admit,
    /// A runner control-plane write: count it, then check the mode and the internal admission.
    AdmitInternal,
}

fn classify(state: &GateState, request: &Request, mode: Mode) -> Verdict {
    // A matched route always has a template; the 404 fallback has none and is left alone.
    let Some(matched) = request.extensions().get::<MatchedPath>() else {
        return Verdict::Pass;
    };
    let matched = matched.as_str();
    let template = state.routes.public_template(matched).unwrap_or(matched);
    if mode == Mode::Moved {
        return if is_move_route(template)
            || template.starts_with("/api/health")
            || template == "/api/v1/version"
        {
            Verdict::Pass
        } else {
            Verdict::Moved
        };
    }
    if mode == Mode::Moving && COLLAB_PATHS.contains(&template) {
        return Verdict::Refuse;
    }
    let method = request.method();
    if is_read_class(method, template) || is_allowed(method, template) {
        Verdict::Pass
    } else if is_internal(template) {
        Verdict::AdmitInternal
    } else {
        Verdict::Admit
    }
}

async fn gate(State(state): State<GateState>, request: Request, next: Next) -> Response {
    let mode = state.mode.mode();
    if mode == Mode::Receiving {
        return next.run(request).await;
    }
    match classify(&state, &request, mode) {
        Verdict::Pass => next.run(request).await,
        Verdict::Refuse => refusal(),
        Verdict::Moved => moved(&state.mode),
        // Count first, then check the mode (see `ModeWatcher::admit`): a write admitted while
        // normal is counted, so a freeze that starts a moment later waits for it.
        Verdict::Admit => match state.mode.admit() {
            Ok(guard) => hold_until_finished(next.run(request).await, guard),
            Err(_) => refusal(),
        },
        Verdict::AdmitInternal => match state.mode.admit_internal() {
            Ok(guard) => hold_until_finished(next.run(request).await, guard),
            Err(_) => refusal(),
        },
    }
}

/// Keeps `guard` until the response body has been read to its end or dropped.
fn hold_until_finished(response: Response, guard: InflightGuard) -> Response {
    use axum::body::HttpBody as _;
    let (parts, body) = response.into_parts();
    if body.is_end_stream() {
        return Response::from_parts(parts, body);
    }
    // `unfold` panics when polled after its end, and layers around the gate may poll once more,
    // so the stream is fused.
    let stream = futures_util::stream::unfold(
        (body.into_data_stream(), Some(guard)),
        |(mut data, guard)| async move {
            let item = data.next().await?;
            Some((item, (data, guard)))
        },
    )
    .fuse();
    Response::from_parts(parts, Body::from_stream(stream))
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;
    use http_body_util::BodyExt as _;
    use std::convert::Infallible;
    use wrapt_relocation::mode::Inflight;

    /// A consumer may poll a body once more after its end (the layers around the gate do); the
    /// held body must answer `None` again, not panic, and must release the in-flight count.
    #[tokio::test]
    async fn held_body_is_fused_and_releases_the_guard() {
        let inflight = Inflight::default();
        let guard = inflight.enter();
        let chunks = futures_util::stream::iter([
            Ok::<_, Infallible>(Bytes::from_static(b"a")),
            Ok(Bytes::from_static(b"b")),
        ]);
        let response = Response::new(Body::from_stream(chunks));
        let mut body = hold_until_finished(response, guard).into_body();
        assert_eq!(
            inflight.count(),
            1,
            "the guard is held while the body is read"
        );

        let mut data = Vec::new();
        while let Some(frame) = body.frame().await {
            data.extend_from_slice(frame.unwrap().data_ref().unwrap());
        }
        assert_eq!(data, b"ab");
        assert!(
            body.frame().await.is_none(),
            "polling after the end answers None"
        );
        assert_eq!(inflight.count(), 0, "the guard is released at the end");
    }
}
