//! Public verification keys for identity's gateway tickets (ADR-0009).

use axum::extract::State;
use axum::http::HeaderValue;
use axum::http::header::CACHE_CONTROL;
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use utoipa::ToSchema;
use utoipa_axum::routes;
use wrapt_http::ApiRouter;
use wrapt_identity::Identity;

/// RFC 7517 public verification keys, current first.
#[derive(Serialize, ToSchema)]
struct TicketJwks {
    keys: Vec<TicketJwk>,
}

/// An RFC 8037 Ed25519 public verification key.
#[derive(Serialize, ToSchema)]
struct TicketJwk {
    /// Key type: `OKP`.
    kty: String,
    /// Curve: `Ed25519`.
    crv: String,
    /// Raw public key, base64url without padding.
    x: String,
    /// First sixteen hex characters of SHA-256 over the raw public key.
    kid: String,
    /// Algorithm: `EdDSA`.
    alg: String,
    /// Key purpose: `sig`.
    #[serde(rename = "use")]
    use_: String,
}

/// Both listeners publish the same public-only shape and cache policy.
pub(super) fn response(identity: &Identity) -> Response {
    let keys = identity
        .tickets()
        .jwks()
        .keys
        .into_iter()
        .map(|key| TicketJwk {
            kty: key.kty,
            crv: key.crv,
            x: key.x,
            kid: key.kid,
            alg: key.alg,
            use_: key.use_,
        })
        .collect();
    let mut response = axum::Json(TicketJwks { keys }).into_response();
    response.headers_mut().insert(
        CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=300"),
    );
    response
}

#[utoipa::path(
    get,
    path = "/api/v1/auth/jwks",
    operation_id = "auth_jwks",
    tag = "platform",
    security(()),
    responses((status = 200, description = "Gateway ticket verification keys", body = TicketJwks,
        headers(("Cache-Control" = String, description = "public, max-age=300"))))
)]
async fn jwks(State(identity): State<Identity>) -> Response {
    response(&identity)
}

pub(super) fn routes(identity: Identity) -> ApiRouter {
    ApiRouter::<Identity>::new()
        .routes(routes!(jwks))
        .with_state(identity)
}
