//! The thin REST client (D8): `reqwest` without redirects, a bearer key from the connection's
//! [`TokenSource`], a base URL per connection, every call admitted and reported through the
//! [`CallGate`], and Granola's answers mapped to [`ConnectorError`]s.
//!
//! * `429` is [`RateLimited`](ConnectorError::RateLimited) with `Retry-After` (else 5 s).
//! * `401`/`403` report the key as rejected, retry once with a fresh [`TokenSource`] token, then
//!   [`InvalidGrant`](ConnectorError::InvalidGrant).
//! * `5xx`, timeouts and connection errors are [`Transient`](ConnectorError::Transient).
//! * `404` is [`NotFound`](ConnectorError::NotFound).
//! * `413` is [`Permanent`](ConnectorError::Permanent) with code [`TRANSCRIPT_TOO_LARGE`]: Granola
//!   refuses `include=transcript` for a long meeting. Callers fall back to the transcript pages
//!   ([`Client::get_transcript_page`]); [`is_transcript_too_large`] tells it from other refusals.
//! * Any other `4xx` is `Permanent` with code `http_<status>`.
//! * A body of an unexpected shape is `Permanent` with code `bad_response`.
//!
//! The key is read per attempt and never stored, printed or put in an error.

use std::fmt;
use std::time::Duration;

use bytes::Bytes;
use http::{HeaderMap, Method};
use secrecy::ExposeSecret;
use serde::de::DeserializeOwned;
use url::Url;
use wrapt_core::time::Timestamp;
use wrapt_integrations_api::sdk::{
    CallGate, CallOutcome, ConnCtx, ConnectorError, TokenSource, parse_retry_after,
};

use crate::model::{FoldersPage, Note, NotesPage, TranscriptPage};

/// The sent `User-Agent`: never a person's name or address.
pub const USER_AGENT: &str = "wrapt-integrations";
/// The limiter key of the workspace API key (one key, one bucket).
pub const GATE_KEY: &str = "granola:workspace";
/// Calls a minute: under Granola's sustained 300 a minute (5 a second).
pub const PER_MINUTE: u32 = 240;
/// The `Permanent` code of a `413`: the transcript is too long to inline.
pub const TRANSCRIPT_TOO_LARGE: &str = "transcript_too_large";
/// The largest transcript page.
pub const TRANSCRIPT_PAGE_SIZE: u32 = 100;
/// The largest folder page.
pub const FOLDER_PAGE_SIZE: u32 = 30;
/// Used when Granola limits us without saying for how long (the docs do not mention
/// `Retry-After`).
const DEFAULT_WAIT: Duration = Duration::from_secs(5);

/// Whether `error` is the `413` of [`TRANSCRIPT_TOO_LARGE`].
#[must_use]
pub fn is_transcript_too_large(error: &ConnectorError) -> bool {
    matches!(error, ConnectorError::Permanent { code, .. } if code == TRANSCRIPT_TOO_LARGE)
}

/// A successful (2xx) answer.
#[derive(Debug)]
pub struct Reply {
    /// The raw body.
    pub body: Bytes,
}

impl Reply {
    /// The body as `T`.
    ///
    /// # Errors
    /// [`ConnectorError::Permanent`] with code `bad_response` for a body of another shape.
    pub fn json<T: DeserializeOwned>(&self) -> Result<T, ConnectorError> {
        serde_json::from_slice(&self.body).map_err(|e| ConnectorError::Permanent {
            code: "bad_response".to_owned(),
            message: format!("unexpected response body: {e}"),
        })
    }
}

/// How one call is addressed, admitted and authenticated.
#[derive(Clone, Copy)]
pub struct Via<'a> {
    /// The API's base URL (from server configuration), for example `https://public-api.granola.ai`.
    pub base: &'a Url,
    /// The rate limit and breaker in front of Granola.
    pub gate: &'a dyn CallGate,
    /// The workspace API key, refreshed on demand.
    pub tokens: &'a dyn TokenSource,
    /// The time, for `Retry-After` dates.
    pub now: Timestamp,
}

impl<'a> Via<'a> {
    /// The call setup of a connection's context.
    #[must_use]
    pub fn of(base: &'a Url, conn: &'a ConnCtx) -> Self {
        Self {
            base,
            gate: &*conn.gate,
            tokens: &*conn.tokens,
            now: conn.now,
        }
    }
}

impl fmt::Debug for Via<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Via")
            .field("base", &self.base.as_str())
            .finish_non_exhaustive()
    }
}

/// The parameters of `GET /v1/notes`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListNotes {
    /// Only notes created after this instant.
    pub created_after: Option<Timestamp>,
    /// Only notes created before this instant.
    pub created_before: Option<Timestamp>,
    /// Only notes updated after this instant.
    pub updated_after: Option<Timestamp>,
    /// Only notes in this folder or its subfolders (`fol_...`).
    pub folder_id: Option<String>,
    /// Only notes in this space (`spa_...`).
    pub space_id: Option<String>,
    /// The cursor of the page to read.
    pub cursor: Option<String>,
    /// The page size, 1 to 30 (Granola's default is 10).
    pub page_size: Option<u32>,
}

/// The HTTP client.
#[derive(Debug, Clone)]
pub struct Client {
    http: reqwest::Client,
}

impl Client {
    /// A client, or `None` when the TLS stack cannot start.
    #[must_use]
    pub fn new() -> Option<Self> {
        // The workspace's reqwest has no TLS provider of its own; keep one installed earlier.
        let _ = rustls::crypto::ring::default_provider().install_default();
        let http = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .build()
            .ok()?;
        Some(Self { http })
    }

    /// `base` with `segments` appended (each percent-encoded) and `query`.
    #[must_use]
    pub fn url(base: &Url, segments: &[&str], query: &[(&str, String)]) -> Url {
        let mut url = base.clone();
        if let Ok(mut path) = url.path_segments_mut() {
            path.pop_if_empty();
            path.extend(segments);
        }
        if !query.is_empty() {
            url.query_pairs_mut()
                .extend_pairs(query.iter().map(|(k, v)| (*k, v.as_str())));
        }
        url
    }

    /// `GET /v1/notes`.
    ///
    /// # Errors
    /// See the module documentation.
    pub async fn list_notes(
        &self,
        via: &Via<'_>,
        params: &ListNotes,
    ) -> Result<NotesPage, ConnectorError> {
        let mut query: Vec<(&str, String)> = Vec::new();
        if let Some(t) = params.created_after {
            query.push(("created_after", t.to_string()));
        }
        if let Some(t) = params.created_before {
            query.push(("created_before", t.to_string()));
        }
        if let Some(t) = params.updated_after {
            query.push(("updated_after", t.to_string()));
        }
        if let Some(v) = &params.folder_id {
            query.push(("folder_id", v.clone()));
        }
        if let Some(v) = &params.space_id {
            query.push(("space_id", v.clone()));
        }
        if let Some(v) = &params.cursor {
            query.push(("cursor", v.clone()));
        }
        if let Some(v) = params.page_size {
            query.push(("page_size", v.to_string()));
        }
        let url = Self::url(via.base, &["v1", "notes"], &query);
        self.get(via, url).await?.json()
    }

    /// `GET /v1/notes/{id}`, with the whole transcript when `include_transcript`.
    ///
    /// # Errors
    /// See the module documentation; a `413` (a transcript too long to inline) is
    /// [`TRANSCRIPT_TOO_LARGE`].
    pub async fn get_note(
        &self,
        via: &Via<'_>,
        id: &str,
        include_transcript: bool,
    ) -> Result<Note, ConnectorError> {
        let query: Vec<(&str, String)> = if include_transcript {
            vec![("include", "transcript".to_owned())]
        } else {
            Vec::new()
        };
        let url = Self::url(via.base, &["v1", "notes", id], &query);
        self.get(via, url).await?.json()
    }

    /// `GET /v1/notes/{id}/transcript`: one page of the transcript.
    ///
    /// # Errors
    /// See the module documentation.
    pub async fn get_transcript_page(
        &self,
        via: &Via<'_>,
        id: &str,
        cursor: Option<&str>,
        page_size: Option<u32>,
    ) -> Result<TranscriptPage, ConnectorError> {
        let mut query: Vec<(&str, String)> = Vec::new();
        if let Some(c) = cursor {
            query.push(("cursor", c.to_owned()));
        }
        if let Some(n) = page_size {
            query.push(("page_size", n.to_string()));
        }
        let url = Self::url(via.base, &["v1", "notes", id, "transcript"], &query);
        self.get(via, url).await?.json()
    }

    /// `GET /v1/folders`: one page of up to [`FOLDER_PAGE_SIZE`] folders.
    ///
    /// # Errors
    /// See the module documentation.
    pub async fn list_folders(
        &self,
        via: &Via<'_>,
        cursor: Option<&str>,
    ) -> Result<FoldersPage, ConnectorError> {
        let mut query = vec![("page_size", FOLDER_PAGE_SIZE.to_string())];
        if let Some(c) = cursor {
            query.push(("cursor", c.to_owned()));
        }
        let url = Self::url(via.base, &["v1", "folders"], &query);
        self.get(via, url).await?.json()
    }

    /// GETs `url` through the gate with the bearer key; after a `401`/`403` retries once with the
    /// next key the [`TokenSource`] offers.
    async fn get(&self, via: &Via<'_>, url: Url) -> Result<Reply, ConnectorError> {
        let mut attempt = 0;
        loop {
            let token = via.tokens.access_token().await?;
            match self.get_once(via, url.clone(), token.expose_secret()).await {
                Err(ConnectorError::Unauthorized) => {
                    via.tokens.rejected(&token).await;
                    attempt += 1;
                    if attempt >= 2 {
                        return Err(ConnectorError::InvalidGrant(
                            "Granola rejected the API key".to_owned(),
                        ));
                    }
                }
                other => return other,
            }
        }
    }

    async fn get_once(
        &self,
        via: &Via<'_>,
        url: Url,
        bearer: &str,
    ) -> Result<Reply, ConnectorError> {
        let Via { gate, now, .. } = *via;
        gate.admit(GATE_KEY, PER_MINUTE).await?;
        let request = self
            .http
            .request(Method::GET, url)
            .header(http::header::AUTHORIZATION, format!("Bearer {bearer}"))
            .header(http::header::ACCEPT, "application/json");
        let response = match request.send().await {
            Ok(r) => r,
            Err(error) => {
                gate.record(CallOutcome::Failure).await;
                return Err(ConnectorError::Transient(format!(
                    "request failed: {}",
                    error.without_url()
                )));
            }
        };
        let status = response.status().as_u16();
        let headers = response.headers().clone();
        let bytes = match response.bytes().await {
            Ok(b) => b,
            Err(error) => {
                gate.record(CallOutcome::Failure).await;
                return Err(ConnectorError::Transient(format!(
                    "reading the response failed: {}",
                    error.without_url()
                )));
            }
        };
        if (200..300).contains(&status) {
            gate.record(CallOutcome::Ok).await;
            return Ok(Reply { body: bytes });
        }
        if status == 429 {
            let retry_after = retry_after(&headers, now);
            gate.record(CallOutcome::RateLimited { retry_after }).await;
            return Err(ConnectorError::RateLimited { retry_after });
        }
        if status >= 500 {
            gate.record(CallOutcome::Failure).await;
            return Err(ConnectorError::Transient(format!(
                "Granola answered {status}"
            )));
        }
        // The provider is up and answered: not a failure for the breaker.
        gate.record(CallOutcome::Ok).await;
        Err(match status {
            401 | 403 => ConnectorError::Unauthorized,
            404 => ConnectorError::NotFound,
            413 => ConnectorError::Permanent {
                code: TRANSCRIPT_TOO_LARGE.to_owned(),
                message: "the transcript is too long to return inline".to_owned(),
            },
            _ => ConnectorError::Permanent {
                code: format!("http_{status}"),
                message: String::new(),
            },
        })
    }
}

fn retry_after(headers: &HeaderMap, now: Timestamp) -> Duration {
    headers
        .get(http::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| parse_retry_after(v, now))
        .unwrap_or(DEFAULT_WAIT)
}
