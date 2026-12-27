//! The only route from the outside gateway to core state. No response bodies or URLs are logged.

use crate::Settings;
use bytes::Bytes;
use jsonwebtoken::jwk::JwkSet;
use reqwest::{
    StatusCode,
    header::{AUTHORIZATION, HeaderValue},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::fmt;
use uuid::Uuid;
use wrapt_console_api::dto::*;
use wrapt_core::id::UserId;
use wrapt_tunnel_api::timing::ACCESS_CHECK_TIMEOUT;

/// Stable, credential-free internal API failures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CoreError {
    /// The service account is not authorized.
    #[error("core forbidden")]
    Forbidden,
    /// The entity or ticket does not exist.
    #[error("core not found")]
    NotFound,
    /// A stale incarnation, replay or immutable recording conflict.
    #[error("core conflict")]
    Conflict,
    /// Ticket expiry (HTTP 410).
    #[error("ticket expired")]
    Expired,
    /// Timeout, network failure or a server error; safe to retry ingestion.
    #[error("core unavailable")]
    Unavailable,
    /// An unexpected status, including successful statuses other than 200.
    #[error("unexpected core status {0}")]
    Other(u16),
    /// A successful response could not be decoded.
    #[error("invalid core response")]
    InvalidResponse,
    /// Invalid credential header or HTTP client setup.
    #[error("invalid core client configuration")]
    Configuration,
}

/// Identity registered by the winning single-use ticket consumer.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct ConsumedTicket {
    /// Expected gateway audience.
    pub audience: String,
    /// Registered ticket subject.
    pub subject: UserId,
}

/// One preview access timestamp to refresh. Wire shape of the core's private touch DTO.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreviewTouch {
    /// Canonical thread key.
    pub thread_key: String,
    /// Provider machine incarnation.
    pub machine_id: String,
    /// Preview destination port.
    pub port: u16,
}

/// Cloneable authenticated client. Authentication is applied only to internal API calls,
/// never as a default header, so presigned storage PUTs cannot inherit the token.
#[derive(Clone)]
pub struct CoreClient {
    http: reqwest::Client,
    base: String,
    auth: HeaderValue,
}

impl fmt::Debug for CoreClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CoreClient").finish_non_exhaustive()
    }
}

impl CoreClient {
    /// Builds the client with the shared ten-second authorization timeout, no redirects/proxy.
    /// # Errors
    /// Invalid token header or client setup. Values are never included in the error.
    pub fn new(settings: &Settings) -> Result<Self, CoreError> {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let mut auth = HeaderValue::from_str(&format!("Bearer {}", settings.core_token.expose()))
            .map_err(|_| CoreError::Configuration)?;
        auth.set_sensitive(true);
        let http = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(ACCESS_CHECK_TIMEOUT)
            .connect_timeout(ACCESS_CHECK_TIMEOUT)
            .user_agent("wrapt-gateway")
            .build()
            .map_err(|_| CoreError::Configuration)?;
        Ok(Self {
            http,
            base: settings.core_url.trim_end_matches('/').into(),
            auth,
        })
    }
    async fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T, CoreError> {
        let r = self
            .http
            .get(format!("{}{path}", self.base))
            .header(AUTHORIZATION, self.auth.clone())
            .send()
            .await
            .map_err(|_| CoreError::Unavailable)?;
        checked(r)?
            .json()
            .await
            .map_err(|error| decode_error(&error))
    }
    async fn post<B: Serialize + ?Sized>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<reqwest::Response, CoreError> {
        checked(
            self.http
                .post(format!("{}{path}", self.base))
                .header(AUTHORIZATION, self.auth.clone())
                .header("Idempotency-Key", Uuid::now_v7().to_string())
                .json(body)
                .send()
                .await
                .map_err(|_| CoreError::Unavailable)?,
        )
    }
    async fn post_json<B: Serialize + ?Sized, T: DeserializeOwned>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<T, CoreError> {
        self.post(path, body)
            .await?
            .json()
            .await
            .map_err(|error| decode_error(&error))
    }
    /// Fetches the internal Ed25519 JWKS.
    /// # Errors
    /// An internal API failure.
    pub async fn jwks(&self) -> Result<JwkSet, CoreError> {
        self.get("/api/internal/tickets/jwks").await
    }
    /// Consumes a ticket once. Exactly HTTP 200 is accepted.
    /// # Errors
    /// Replay, expiry, unknown ticket or an internal API failure.
    pub async fn consume_ticket(&self, jti: Uuid) -> Result<ConsumedTicket, CoreError> {
        self.post_json(
            &format!("/api/internal/tickets/{jti}:consume"),
            &serde_json::json!({}),
        )
        .await
    }
    /// Rechecks one batch of live connections (G6b and G7).
    /// # Errors
    /// An internal API failure.
    pub async fn access(
        &self,
        request: &AccessCheckRequest,
    ) -> Result<AccessCheckResponse, CoreError> {
        self.post_json("/api/internal/console/access", request)
            .await
    }
    /// Validates and refreshes an authenticated tunnel incarnation.
    /// # Errors
    /// Stale or unknown machine, or an internal API failure.
    pub async fn register_tunnel(
        &self,
        request: &TunnelRegisterRequest,
    ) -> Result<TunnelRegisterResponse, CoreError> {
        self.post_json("/api/internal/console/tunnels", request)
            .await
    }
    /// Registers immutable recording metadata.
    /// # Errors
    /// Conflict, rejection or an internal API failure.
    pub async fn register_recording(
        &self,
        request: &RecordingRegister,
    ) -> Result<RecordingRegisterResponse, CoreError> {
        self.post_json("/api/internal/console/recordings", request)
            .await
    }
    /// Publishes an uploaded staging chunk after core integrity checks.
    /// # Errors
    /// Conflict, rejection or an internal API failure.
    pub async fn complete_recording(
        &self,
        id: Uuid,
        seq: u64,
        request: &RecordingComplete,
    ) -> Result<RecordingRegisterResponse, CoreError> {
        self.post_json(
            &format!("/api/internal/console/recordings/{id}/{seq}:complete"),
            request,
        )
        .await
    }
    /// Sends session metadata to core audit.
    /// # Errors
    /// An internal API failure.
    pub async fn session(&self, event: &SessionEvent) -> Result<(), CoreError> {
        self.post("/api/internal/console/sessions", event)
            .await
            .map(|_| ())
    }
    /// Forwards the certificate-bound listening-port snapshot.
    /// # Errors
    /// An internal API failure.
    pub async fn report_ports(&self, report: &PortsReport) -> Result<(), CoreError> {
        self.post("/api/internal/console/previews", report)
            .await
            .map(|_| ())
    }
    /// Refreshes preview access timestamps.
    /// # Errors
    /// An internal API failure.
    pub async fn touch_previews(&self, previews: &[PreviewTouch]) -> Result<(), CoreError> {
        self.post(
            "/api/internal/console/previews:touch",
            &serde_json::json!({"previews":previews}),
        )
        .await
        .map(|_| ())
    }
    /// Fetches the public SSH CA key.
    /// # Errors
    /// An internal API failure.
    pub async fn ssh_ca(&self) -> Result<SshCaResponse, CoreError> {
        self.get("/api/internal/console/ssh-ca").await
    }
    /// PUTs a recording to a presigned staging URL without gateway authorization.
    /// # Errors
    /// Storage network, timeout or HTTP failure; URLs are never included in errors.
    pub async fn upload(&self, url: &str, bytes: Bytes) -> Result<(), CoreError> {
        let r = self
            .http
            .put(url)
            .body(bytes)
            .send()
            .await
            .map_err(|_| CoreError::Unavailable)?;
        if r.status().is_success() {
            Ok(())
        } else {
            Err(status_error(r.status()))
        }
    }
}

fn checked(response: reqwest::Response) -> Result<reqwest::Response, CoreError> {
    if response.status() == StatusCode::OK {
        Ok(response)
    } else {
        Err(status_error(response.status()))
    }
}
fn status_error(status: StatusCode) -> CoreError {
    match status.as_u16() {
        401 | 403 => CoreError::Forbidden,
        404 => CoreError::NotFound,
        409 => CoreError::Conflict,
        410 => CoreError::Expired,
        408 | 429 | 500..=599 => CoreError::Unavailable,
        other => CoreError::Other(other),
    }
}

fn decode_error(error: &reqwest::Error) -> CoreError {
    if error.is_decode() {
        CoreError::InvalidResponse
    } else {
        CoreError::Unavailable
    }
}
