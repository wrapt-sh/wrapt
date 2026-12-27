//! First-party Messages API transport. No retry or lane policy is applied here.

use std::{collections::HashSet, fmt, pin::Pin, time::Duration};

use async_trait::async_trait;
use bytes::Bytes;
use futures_core::Stream;
use futures_util::{StreamExt, stream};
use garde::Validate;
use http::{HeaderMap, HeaderValue, Method, header::CONTENT_TYPE};
use serde::de::DeserializeOwned;
use serde_json::Value;
use url::Url;
use wrapt_ai_api::{BatchId, valid_custom_id};

use super::{
    BatchRequest, BatchResponse, BatchResult, BatchResultItem, BatchResultsStream, Capabilities,
    ErrorClass, MessageResponse, MessagesRequest, Provider, ProviderError, ProviderResponse,
    ProviderStream, ProviderStreamEvent, ResponseMetadata, sse,
};
use crate::config::AnthropicConfig;

pub(crate) const CAPABILITIES: Capabilities = Capabilities {
    server_fallback: true,
    batches: true,
    eu_residency: false,
    web_search: true,
};
const API_VERSION: &str = "2026-10-21";
const FALLBACK_BETA: &str = "server-side-fallback-2026-07-01";

/// A pooled HTTP client for Anthropic. Debug deliberately omits the client, URL and credentials.
#[derive(Clone)]
pub struct AnthropicProvider {
    client: reqwest::Client,
    base_url: Url,
    inference_geo: String,
    timeout: Duration,
}

impl fmt::Debug for AnthropicProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AnthropicProvider").finish_non_exhaustive()
    }
}

impl AnthropicProvider {
    /// What this provider supports, for building the registry before a provider exists (the
    /// registry checks routes even when AI is disabled).
    pub const CAPABILITIES: Capabilities = CAPABILITIES;

    /// Builds a provider from config-layer settings, installing ring for workspace reqwest.
    ///
    /// # Errors
    /// NotConfigured for a blank key; Configuration for invalid settings or client setup.
    pub fn new(config: &AnthropicConfig) -> Result<Self, ProviderError> {
        if config.api_key.expose().trim().is_empty() {
            return Err(ProviderError::new(ErrorClass::NotConfigured));
        }
        let invalid = || ProviderError::new(ErrorClass::Configuration);
        config.validate().map_err(|_| invalid())?;
        let mut base_url = Url::parse(&config.base_url).map_err(|_| invalid())?;
        let path = format!("{}/", base_url.path().trim_end_matches('/'));
        base_url.set_path(&path);
        let headers = default_headers(config)?;
        // Workspace reqwest uses rustls-no-provider. Preserve a provider installed earlier.
        let _ = rustls::crypto::ring::default_provider().install_default();
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .user_agent("wrapt-ai")
            .default_headers(headers)
            .connect_timeout(Duration::from_secs(5))
            .build()
            .map_err(|_| invalid())?;
        Ok(Self {
            client,
            base_url,
            inference_geo: config.inference_geo.clone(),
            timeout: Duration::from_secs(3600),
        })
    }

    /// Sets an HTTP request deadline, including response-body streaming.
    /// The pipeline may also impose the effective route's shorter timeout.
    #[must_use]
    pub const fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    fn endpoint(&self, path: &str) -> Result<Url, ProviderError> {
        self.base_url
            .join(path)
            .map_err(|_| ProviderError::new(ErrorClass::Configuration))
    }

    fn batch_endpoint(&self, id: &BatchId, suffix: &str) -> Result<Url, ProviderError> {
        if id.0.is_empty()
            || !id
                .0
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        {
            return Err(ProviderError::new(ErrorClass::InvalidRequest));
        }
        self.endpoint(&format!("v1/messages/batches/{}{suffix}", id.0))
    }

    async fn execute(
        &self,
        method: Method,
        url: Url,
        body: Option<&Value>,
        fallback: bool,
    ) -> Result<reqwest::Response, ProviderError> {
        let mut request = self.client.request(method, url).timeout(self.timeout);
        if let Some(body) = body {
            let bytes = serde_json::to_vec(body)
                .map_err(|_| ProviderError::new(ErrorClass::InvalidRequest))?;
            request = request.body(bytes);
        }
        if fallback {
            request = request.header("anthropic-beta", FALLBACK_BETA);
        }
        let response = request
            .send()
            .await
            .map_err(|e| ProviderError::transport(&e, ResponseMetadata::default()))?;
        if response.status().is_success() {
            return Ok(response);
        }
        let status = response.status().as_u16();
        let metadata = ResponseMetadata::from_headers(response.headers());
        // Error body text exists only long enough to classify the two documented spend signals.
        let bytes = response
            .bytes()
            .await
            .map_err(|e| ProviderError::transport(&e, metadata.clone()))?;
        let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        Err(ProviderError::from_api(Some(status), &body, metadata))
    }

    async fn messages_stream(
        &self,
        request: &MessagesRequest,
    ) -> Result<ProviderStream, ProviderError> {
        let mut request = request.clone();
        request.stream = true;
        request.inference_geo.clone_from(&self.inference_geo);
        let body = serde_json::to_value(&request)
            .map_err(|_| ProviderError::new(ErrorClass::InvalidRequest))?;
        let response = self
            .execute(
                Method::POST,
                self.endpoint("v1/messages")?,
                Some(&body),
                request.fallbacks.is_some(),
            )
            .await?;
        let metadata = ResponseMetadata::from_headers(response.headers());
        let errors = metadata.clone();
        let source = response
            .bytes_stream()
            .map(move |r| r.map_err(|e| ProviderError::transport(&e, errors.clone())));
        Ok(sse::parse(source, metadata))
    }
}

fn default_headers(config: &AnthropicConfig) -> Result<HeaderMap, ProviderError> {
    let mut key = HeaderValue::from_str(config.api_key.expose())
        .map_err(|_| ProviderError::new(ErrorClass::Configuration))?;
    key.set_sensitive(true);
    let mut headers = HeaderMap::new();
    headers.insert("x-api-key", key);
    headers.insert("anthropic-version", HeaderValue::from_static(API_VERSION));
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    Ok(headers)
}

#[async_trait]
impl Provider for AnthropicProvider {
    fn id(&self) -> &'static str {
        "anthropic"
    }
    fn capabilities(&self) -> Capabilities {
        CAPABILITIES
    }

    async fn send(
        &self,
        request: &MessagesRequest,
    ) -> Result<ProviderResponse<MessageResponse>, ProviderError> {
        if request.stream || request.max_tokens > 16_000 {
            return collect(self.messages_stream(request).await?).await;
        }
        let mut request = request.clone();
        request.inference_geo.clone_from(&self.inference_geo);
        let body = serde_json::to_value(&request)
            .map_err(|_| ProviderError::new(ErrorClass::InvalidRequest))?;
        let response = self
            .execute(
                Method::POST,
                self.endpoint("v1/messages")?,
                Some(&body),
                request.fallbacks.is_some(),
            )
            .await?;
        let response: ProviderResponse<MessageResponse> = json_response(response).await?;
        if response.body.stop_reason.is_none() {
            return Err(ProviderError::with_metadata(
                ErrorClass::Protocol,
                None,
                response.metadata,
            ));
        }
        Ok(response)
    }

    async fn stream(&self, request: &MessagesRequest) -> Result<ProviderStream, ProviderError> {
        self.messages_stream(request).await
    }

    async fn batch_create(
        &self,
        request: &BatchRequest,
    ) -> Result<ProviderResponse<BatchResponse>, ProviderError> {
        let mut request = batch_params(request)?;
        for item in &mut request.requests {
            item.params.inference_geo.clone_from(&self.inference_geo);
        }
        let body = serde_json::to_value(request)
            .map_err(|_| ProviderError::new(ErrorClass::InvalidRequest))?;
        json_response(
            self.execute(
                Method::POST,
                self.endpoint("v1/messages/batches")?,
                Some(&body),
                false,
            )
            .await?,
        )
        .await
    }

    async fn batch_get(
        &self,
        id: &BatchId,
    ) -> Result<ProviderResponse<BatchResponse>, ProviderError> {
        json_response(
            self.execute(Method::GET, self.batch_endpoint(id, "")?, None, false)
                .await?,
        )
        .await
    }

    async fn batch_results(&self, results_url: &str) -> Result<BatchResultsStream, ProviderError> {
        let url =
            Url::parse(results_url).map_err(|_| ProviderError::new(ErrorClass::InvalidRequest))?;
        // The API key must never follow an arbitrary results_url or an HTTP redirect.
        if url.origin() != self.base_url.origin()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
        {
            return Err(ProviderError::new(ErrorClass::InvalidRequest));
        }
        let response = self.execute(Method::GET, url, None, false).await?;
        let metadata = ResponseMetadata::from_headers(response.headers());
        let errors = metadata.clone();
        let source = response
            .bytes_stream()
            .map(move |r| r.map_err(|e| ProviderError::transport(&e, errors.clone())));
        Ok(jsonl(source, metadata))
    }

    async fn batch_cancel(
        &self,
        id: &BatchId,
    ) -> Result<ProviderResponse<BatchResponse>, ProviderError> {
        json_response(
            self.execute(
                Method::POST,
                self.batch_endpoint(id, "/cancel")?,
                None,
                false,
            )
            .await?,
        )
        .await
    }
}

pub(crate) fn batch_params(request: &BatchRequest) -> Result<BatchRequest, ProviderError> {
    let mut seen = HashSet::new();
    if request.requests.is_empty()
        || request.requests.len() > 100_000
        || request
            .requests
            .iter()
            .any(|item| !valid_custom_id(&item.custom_id) || !seen.insert(&item.custom_id))
    {
        return Err(ProviderError::new(ErrorClass::InvalidRequest));
    }
    let mut request = request.clone();
    for item in &mut request.requests {
        item.params.stream = false;
        item.params.fallbacks = None;
    }
    Ok(request)
}

async fn json_response<T: DeserializeOwned>(
    response: reqwest::Response,
) -> Result<ProviderResponse<T>, ProviderError> {
    let metadata = ResponseMetadata::from_headers(response.headers());
    let bytes = response
        .bytes()
        .await
        .map_err(|e| ProviderError::transport(&e, metadata.clone()))?;
    let body = serde_json::from_slice(&bytes)
        .map_err(|_| ProviderError::with_metadata(ErrorClass::Protocol, None, metadata.clone()))?;
    Ok(ProviderResponse { body, metadata })
}

pub(crate) async fn collect(
    mut stream: ProviderStream,
) -> Result<ProviderResponse<MessageResponse>, ProviderError> {
    while let Some(event) = stream.next().await {
        if let ProviderStreamEvent::Done(body) = event? {
            return Ok(ProviderResponse {
                body: *body,
                metadata: stream.metadata,
            });
        }
    }
    Err(ProviderError::with_metadata(
        ErrorClass::Protocol,
        None,
        stream.metadata,
    ))
}

type ByteStream = Pin<Box<dyn Stream<Item = Result<Bytes, ProviderError>> + Send>>;

struct JsonLines {
    source: ByteStream,
    buffer: Vec<u8>,
    eof: bool,
    finished: bool,
    metadata: ResponseMetadata,
}

/// Incremental byte framing also handles CRLF, UTF-8 split across chunks and a final bare line.
pub(crate) fn jsonl<S>(source: S, metadata: ResponseMetadata) -> BatchResultsStream
where
    S: Stream<Item = Result<Bytes, ProviderError>> + Send + 'static,
{
    let state = JsonLines {
        source: Box::pin(source),
        buffer: Vec::new(),
        eof: false,
        finished: false,
        metadata: metadata.clone(),
    };
    let events = stream::unfold(state, |mut state| async move {
        if state.finished {
            return None;
        }
        loop {
            let newline = state.buffer.iter().position(|b| *b == b'\n');
            let length = newline
                .map(|n| n + 1)
                .or_else(|| state.eof.then_some(state.buffer.len()));
            if let Some(length) = length {
                if length == 0 {
                    return None;
                }
                let line: Vec<u8> = state.buffer.drain(..length).collect();
                if line.iter().all(u8::is_ascii_whitespace) {
                    continue;
                }
                let result = parse_line(&line, &state.metadata);
                state.finished = result.is_err();
                return Some((result, state));
            }
            match state.source.next().await {
                Some(Ok(bytes)) => state.buffer.extend_from_slice(&bytes),
                Some(Err(error)) => {
                    state.finished = true;
                    return Some((Err(error), state));
                }
                None => state.eof = true,
            }
        }
    });
    BatchResultsStream {
        metadata,
        events: Box::pin(events),
    }
}

fn parse_line(line: &[u8], metadata: &ResponseMetadata) -> Result<BatchResultItem, ProviderError> {
    let bad = || ProviderError::with_metadata(ErrorClass::Protocol, None, metadata.clone());
    let body: Value = serde_json::from_slice(line).map_err(|_| bad())?;
    let custom_id = body
        .get("custom_id")
        .and_then(Value::as_str)
        .ok_or_else(bad)?
        .to_owned();
    let result = body.get("result").ok_or_else(bad)?;
    let result = match result.get("type").and_then(Value::as_str) {
        Some("succeeded") => {
            let message: MessageResponse =
                serde_json::from_value(result.get("message").cloned().ok_or_else(bad)?)
                    .map_err(|_| bad())?;
            if message.stop_reason.is_none() {
                return Err(bad());
            }
            BatchResult::Succeeded {
                message: Box::new(message),
            }
        }
        Some("errored") => BatchResult::Errored {
            error: ProviderError::from_api(
                None,
                result.get("error").ok_or_else(bad)?,
                metadata.clone(),
            ),
        },
        Some("canceled") => BatchResult::Canceled,
        Some("expired") => BatchResult::Expired,
        _ => return Err(bad()),
    };
    Ok(BatchResultItem { custom_id, result })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn api_key_header_is_sensitive() {
        let config: AnthropicConfig =
            serde_json::from_value(serde_json::json!({"api_key":"sk-ant-test-fake-0000"})).unwrap();
        let provider = AnthropicProvider::new(&config).unwrap();
        let headers = default_headers(&config).unwrap();
        assert!(headers["x-api-key"].is_sensitive());
        assert!(!format!("{headers:?} {provider:?}").contains("sk-ant-test-fake-0000"));
    }

    #[tokio::test]
    async fn jsonl_reads_split_chunks_without_waiting_for_eof_and_rejects_bad_lines() {
        let first =
            Bytes::from_static(b"{\"custom_id\":\"sample\",\"result\":{\"type\":\"expired\"}}\r\n");
        let source = stream::iter(
            first
                .into_iter()
                .map(|b| Ok(Bytes::from(vec![b])))
                .collect::<Vec<_>>(),
        )
        .chain(stream::pending());
        let mut results = jsonl(source, ResponseMetadata::default());
        assert_eq!(results.next().await.unwrap().unwrap().custom_id, "sample");
        drop(results);
        let mut results = jsonl(
            stream::iter(vec![Ok(Bytes::from_static(b"\nnot-json\n"))]),
            ResponseMetadata::default(),
        );
        assert_eq!(
            results.next().await.unwrap().unwrap_err().class,
            ErrorClass::Protocol
        );
        assert!(results.next().await.is_none());
    }
}
