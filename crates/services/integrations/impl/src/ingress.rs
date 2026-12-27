//! The webhook ingress (D11): `POST /v1/{provider}/{endpoint_token}`.
//!
//! The router stands alone: no sessions, CSRF or idempotency layers (the composition serves it
//! on its own listener). Steps: resolve the provider and token (one 404 body for both), read the
//! raw body within the descriptor's limit (413), verify the signature against every active
//! `webhook_secret` of the token's connection (401, counted, nothing stored), answer a handshake
//! without storing it, then in one transaction store the delivery (`ON CONFLICT DO NOTHING`) and
//! enqueue its processing job with the ordering key `<provider>:<resource_id>`.

use std::collections::BTreeMap;

use axum::Router;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use http_body_util::{BodyExt as _, LengthLimitError, Limited};
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_db::Tx;
use wrapt_integrations_api::dto::ConnectionId;
use wrapt_integrations_api::sdk::{
    ConnSelector, CredentialKind, RawRequest, Verified, VerifyError,
};
use wrapt_jobs::JobDraft;

use crate::SCHEMA;
use crate::deliveries::PROCESS_DELIVERY_KIND;
use crate::error::{CoreError, CoreResult};
use crate::rows::{ConnRow, select_conn};
use crate::service::Integrations;

/// The ingress router. Serve it as is on the hooks listener.
pub fn router(integrations: Integrations) -> Router {
    Router::new()
        .route("/v1/{provider}/{endpoint_token}", post(receive))
        .with_state(integrations)
}

fn json_response(status: StatusCode, body: &Value) -> Response {
    (status, axum::Json(body.clone())).into_response()
}

/// One body for an unknown provider and an unknown token.
fn not_found() -> Response {
    json_response(StatusCode::NOT_FOUND, &json!({"error": "not_found"}))
}

fn unavailable() -> Response {
    json_response(
        StatusCode::SERVICE_UNAVAILABLE,
        &json!({"error": "unavailable"}),
    )
}

/// Header names that never reach storage: signatures and credentials.
fn is_sensitive_header(name: &str) -> bool {
    ["signature", "authorization", "cookie", "token", "secret"]
        .iter()
        .any(|needle| name.contains(needle))
}

async fn receive(
    State(svc): State<Integrations>,
    Path((provider, endpoint_token)): Path<(String, String)>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    match receive_inner(&svc, &provider, &endpoint_token, headers, body).await {
        Ok(response) => response,
        Err(error) => {
            tracing::warn!(%error, provider = %provider, "integrations: webhook not stored");
            match error {
                CoreError::Sqlx(_) | CoreError::Db(_) | CoreError::JobsUnavailable => unavailable(),
                _ => json_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    &json!({"error": "internal"}),
                ),
            }
        }
    }
}

async fn token_connection(
    svc: &Integrations,
    provider: &str,
    token: &str,
) -> CoreResult<Option<ConnRow>> {
    let cx = svc.system_cx();
    let mut tx = Tx::begin(svc.db(), SCHEMA, &cx).await?;
    let row =
        sqlx::query_as::<_, ConnRow>(select_conn!("WHERE webhook_token = $1 AND provider = $2"))
            .bind(token)
            .bind(provider)
            .fetch_optional(&mut *tx)
            .await?;
    tx.rollback().await?;
    Ok(row)
}

#[allow(clippy::too_many_lines)]
async fn receive_inner(
    svc: &Integrations,
    provider: &str,
    token: &str,
    headers: HeaderMap,
    body: Body,
) -> CoreResult<Response> {
    let Some(connector) = svc.connector(provider) else {
        return Ok(not_found());
    };
    let Some(webhooks) = connector.webhooks() else {
        return Ok(not_found());
    };
    let Some(descriptor) = svc.descriptor(provider) else {
        return Ok(not_found());
    };
    let metrics = svc.ingress_metrics();
    let Some(token_row) = token_connection(svc, provider, token).await? else {
        return Ok(not_found());
    };

    // The raw body, within the provider's limit.
    let limit = usize::try_from(descriptor.max_body_bytes).unwrap_or(usize::MAX);
    let bytes = match Limited::new(body, limit).collect().await {
        Ok(collected) => collected.to_bytes(),
        Err(error) => {
            return Ok(if error.downcast_ref::<LengthLimitError>().is_some() {
                metrics.inc_delivery(provider, "too_large");
                json_response(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    &json!({"error": "too_large"}),
                )
            } else {
                metrics.inc_delivery(provider, "malformed");
                json_response(StatusCode::BAD_REQUEST, &json!({"error": "bad_request"}))
            });
        }
    };

    // Every active secret version; the connector compares them all in constant time.
    let secrets = match svc
        .active_secrets(
            ConnectionId::from_uuid(token_row.id),
            CredentialKind::WebhookSecret,
            "webhook_verify",
        )
        .await
    {
        Ok(secrets) => secrets,
        Err(wrapt_integrations_api::IntegrationsError::KeyMissing) => Vec::new(),
        Err(error) => {
            tracing::warn!(%error, provider, "integrations: webhook secrets unavailable");
            return Ok(unavailable());
        }
    };
    let verified = match webhooks.verify(
        &RawRequest {
            headers,
            body: bytes,
        },
        &secrets,
    ) {
        Ok(verified) => verified,
        Err(VerifyError::Malformed(_)) => {
            metrics.inc_delivery(provider, "malformed");
            return Ok(json_response(
                StatusCode::BAD_REQUEST,
                &json!({"error": "bad_request"}),
            ));
        }
        Err(error) => {
            metrics.inc_verification_failure(provider);
            metrics.inc_delivery(provider, "unauthorized");
            tracing::warn!(
                provider,
                connection_id = %token_row.id,
                reason = %error,
                "integrations: webhook verification failed"
            );
            return Ok(json_response(
                StatusCode::UNAUTHORIZED,
                &json!({"error": "unauthorized"}),
            ));
        }
    };

    let delivery = match verified {
        Verified::Handshake(reply) => {
            metrics.inc_delivery(provider, "handshake");
            let mut response = Response::new(Body::from(reply.body));
            *response.status_mut() = StatusCode::from_u16(reply.status).unwrap_or(StatusCode::OK);
            if let Ok(value) = HeaderValue::from_str(&reply.content_type) {
                response.headers_mut().insert(header::CONTENT_TYPE, value);
            }
            return Ok(response);
        }
        Verified::Delivery(delivery) => delivery,
    };

    // Route: the connection of the delivery's account, else the token's. An
    // explicit account without a live connection is not the token's business:
    // the delivery is acknowledged and dropped.
    let connection_id = match &delivery.account_id {
        Some(account) => {
            match svc
                .find_connection(provider, &ConnSelector::ExternalAccount(account.clone()))
                .await?
            {
                Some(row) => row.id,
                None => {
                    metrics.inc_delivery(provider, "ignored");
                    return Ok(json_response(StatusCode::OK, &json!({"status": "ignored"})));
                }
            }
        }
        None => token_row.id,
    };
    let stored_headers: BTreeMap<&String, &String> = delivery
        .headers
        .iter()
        .filter(|(name, _)| !is_sensitive_header(&name.to_ascii_lowercase()))
        .collect();
    let id = Uuid::now_v7();
    let ordering_key = format!("{provider}:{}", delivery.resource_id);
    let cx = svc.system_cx();
    let jobs = svc.jobs()?;
    let mut tx = Tx::begin(svc.db(), SCHEMA, &cx).await?;
    let inserted: Option<Uuid> = sqlx::query_scalar(
        "INSERT INTO integrations.webhook_delivery \
         (id, provider, connection_id, dedupe_key, event_type, resource_id, status, headers, \
          payload, received_at) \
         VALUES ($1, $2, $3, $4, $5, $6, 'received', $7, $8, $9) \
         ON CONFLICT (provider, dedupe_key) DO NOTHING RETURNING id",
    )
    .bind(id)
    .bind(provider)
    .bind(connection_id)
    .bind(&delivery.dedupe_key)
    .bind(&delivery.event_type)
    .bind(&delivery.resource_id)
    .bind(serde_json::to_value(&stored_headers)?)
    .bind(&delivery.payload)
    .bind(svc.clock().now())
    .fetch_optional(&mut *tx)
    .await?;
    if inserted.is_none() {
        tx.rollback().await?;
        metrics.inc_delivery(provider, "duplicate");
        return Ok(json_response(
            StatusCode::OK,
            &json!({"status": "duplicate"}),
        ));
    }
    jobs.enqueue(
        &mut tx,
        JobDraft::new(PROCESS_DELIVERY_KIND, &json!({"delivery_id": id}))
            .ordering_key(&ordering_key),
    )
    .await?;
    tx.commit().await?;
    metrics.inc_delivery(provider, "accepted");
    Ok(json_response(
        StatusCode::ACCEPTED,
        &json!({"status": "accepted"}),
    ))
}
