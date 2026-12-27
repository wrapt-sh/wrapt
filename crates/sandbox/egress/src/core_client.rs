//! The client of the core's internal sandbox routes (AG3 plan D6, D8). Authenticates with the
//! egress service account's token; never logs a response body (a session holds credentials).

use std::fmt;
use std::time::Duration;

use reqwest::StatusCode;
use reqwest::header::{AUTHORIZATION, HeaderValue};
use uuid::Uuid;
use wrapt_egress_api::internal::{
    DIRECTORY_PATH, DirectoryResponse, RECORDS_PATH, RecordBatch, SessionResponse, session_path,
};

use crate::config::Settings;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// What a session request came to.
#[derive(Debug)]
pub enum SessionOutcome {
    /// A fresh session.
    Granted(Box<SessionResponse>),
    /// `404`: the sandbox has no grant.
    NotFound,
    /// `410 grant_revoked`: the grant is revoked; the cached token must go at once.
    Revoked,
    /// Anything else (the core is down, slow or confused): keep what is cached.
    Failed,
}

/// Why posting a batch did not finish.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PostError {
    /// Network trouble or a `5xx`, `408`, `409`, `428`, `429`: retry the same batch and key.
    Retry,
    /// Another `4xx`: the core will never take this batch.
    Rejected(u16),
}

/// The core's internal API.
#[derive(Clone)]
pub struct CoreClient {
    http: reqwest::Client,
    base: String,
    auth: HeaderValue,
}

impl fmt::Debug for CoreClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CoreClient")
            .field("base", &self.base)
            .finish_non_exhaustive()
    }
}

impl CoreClient {
    /// A client for the core named in `settings`.
    ///
    /// # Errors
    ///
    /// The service token is not a valid header value, or the HTTP client cannot be built.
    pub fn new(settings: &Settings) -> Result<Self, String> {
        // reqwest is built without a crypto provider of its own; installing twice is harmless.
        let _ = rustls::crypto::ring::default_provider().install_default();
        let mut auth =
            HeaderValue::from_str(&format!("Bearer {}", settings.service_token.expose()))
                .map_err(|_| "the service token is not a valid header value".to_owned())?;
        auth.set_sensitive(true);
        let http = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(settings.connect_timeout())
            .timeout(REQUEST_TIMEOUT)
            .build()
            .map_err(|e| format!("cannot build the HTTP client: {e}"))?;
        Ok(Self {
            http,
            base: settings.core_url.clone(),
            auth,
        })
    }

    fn get(&self, path: &str) -> reqwest::RequestBuilder {
        self.http
            .get(format!("{}{path}", self.base))
            .header(AUTHORIZATION, self.auth.clone())
    }

    /// `GET /api/internal/sandbox/egress`; `None` on any failure (the snapshot stays).
    pub async fn directory(&self) -> Option<DirectoryResponse> {
        let response = self.get(DIRECTORY_PATH).send().await.ok()?;
        if response.status() != StatusCode::OK {
            return None;
        }
        response.json().await.ok()
    }

    /// `GET /api/internal/sandbox/{id}/session`.
    pub async fn session(&self, sandbox: &str) -> SessionOutcome {
        let Ok(response) = self.get(&session_path(sandbox)).send().await else {
            return SessionOutcome::Failed;
        };
        match response.status() {
            StatusCode::OK => match response.json::<SessionResponse>().await {
                Ok(s) => SessionOutcome::Granted(Box::new(s)),
                Err(_) => SessionOutcome::Failed,
            },
            StatusCode::NOT_FOUND => SessionOutcome::NotFound,
            StatusCode::GONE => SessionOutcome::Revoked,
            _ => SessionOutcome::Failed,
        }
    }

    /// `POST /api/internal/sandbox/egress/records` with the batch's fixed `Idempotency-Key`.
    ///
    /// # Errors
    ///
    /// [`PostError::Retry`] for failures worth retrying, [`PostError::Rejected`] otherwise.
    pub async fn post_records(&self, key: Uuid, batch: &RecordBatch) -> Result<(), PostError> {
        let response = self
            .http
            .post(format!("{}{RECORDS_PATH}", self.base))
            .header(AUTHORIZATION, self.auth.clone())
            .header("Idempotency-Key", key.to_string())
            .json(batch)
            .send()
            .await
            .map_err(|_| PostError::Retry)?;
        let status = response.status();
        if status.is_success() {
            Ok(())
        } else if status.is_server_error()
            || matches!(status.as_u16(), 401 | 403 | 408 | 409 | 428 | 429)
        {
            Err(PostError::Retry)
        } else {
            Err(PostError::Rejected(status.as_u16()))
        }
    }
}
