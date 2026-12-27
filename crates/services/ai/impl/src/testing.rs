//! Opt-in scripted provider. It shares production decoders and records bodies only.

use std::{collections::VecDeque, fmt, sync::Mutex};

use async_trait::async_trait;
use bytes::Bytes;
use futures_util::stream;
use http::HeaderMap;
use serde::de::DeserializeOwned;
use serde_json::Value;
use wrapt_ai_api::BatchId;

use crate::provider::{
    BatchRequest, BatchResponse, BatchResultsStream, Capabilities, ErrorClass, MessageResponse,
    MessagesRequest, Provider, ProviderError, ProviderResponse, ProviderStream, ResponseMetadata,
    anthropic::{CAPABILITIES, batch_params, collect, jsonl},
    sse,
};

/// Number of calls currently awaiting this instance's lane permit. This test-only
/// observation lets a held provider response prove serialization without sleeps.
#[must_use]
pub fn lane_waiters(ai: &crate::Ai, lane: wrapt_ai_api::Lane) -> usize {
    ai.inner
        .as_ref()
        .map_or(0, |inner| inner.gate.waiters(lane))
}

/// An HTTP-shaped scripted reply. Debug never includes headers or body contents.
pub struct ScriptedResponse {
    status: u16,
    headers: HeaderMap,
    body: ScriptedBody,
}

enum ScriptedBody {
    Json(Value),
    Sse(Vec<String>),
    Jsonl(String),
}

impl fmt::Debug for ScriptedResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScriptedResponse")
            .field("status", &self.status)
            .finish_non_exhaustive()
    }
}

impl ScriptedResponse {
    /// A JSON reply, including provider error responses with arbitrary messages.
    #[must_use]
    pub fn json(status: u16, headers: HeaderMap, body: Value) -> Self {
        Self {
            status,
            headers,
            body: ScriptedBody::Json(body),
        }
    }

    /// A sequence of encoded SSE frames, passed through the real eventsource parser.
    #[must_use]
    pub fn sse(status: u16, headers: HeaderMap, events: Vec<String>) -> Self {
        Self {
            status,
            headers,
            body: ScriptedBody::Sse(events),
        }
    }

    /// JSONL results, passed through the real incremental batch-results parser.
    #[must_use]
    pub fn jsonl(status: u16, headers: HeaderMap, body: String) -> Self {
        Self {
            status,
            headers,
            body: ScriptedBody::Jsonl(body),
        }
    }
}

#[derive(Default)]
struct State {
    answers: VecDeque<ScriptedResponse>,
    requests: Vec<Value>,
}

/// A deterministic provider with a FIFO script and body-only request recording.
/// An exhausted script returns a content-free Protocol error rather than repeating success.
pub struct FakeProvider {
    state: Mutex<State>,
    capabilities: Capabilities,
}

impl fmt::Debug for FakeProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FakeProvider").finish_non_exhaustive()
    }
}

impl Default for FakeProvider {
    fn default() -> Self {
        Self::new(Vec::new())
    }
}

impl FakeProvider {
    /// Starts a FIFO script. Each transport operation consumes exactly one answer.
    #[must_use]
    pub fn new(answers: Vec<ScriptedResponse>) -> Self {
        Self {
            state: Mutex::new(State {
                answers: answers.into(),
                requests: Vec::new(),
            }),
            capabilities: CAPABILITIES,
        }
    }

    /// Advertises different features for route-registration tests.
    #[must_use]
    pub const fn with_capabilities(mut self, capabilities: Capabilities) -> Self {
        self.capabilities = capabilities;
        self
    }

    /// Adds another reply without changing previous request records.
    pub fn push(&self, answer: ScriptedResponse) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .answers
            .push_back(answer);
    }

    /// Request bodies in transport order. Bodyless GET/cancel requests are represented by null.
    /// No request headers or API keys are ever accepted by this fake.
    #[must_use]
    pub fn requests(&self) -> Vec<Value> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .requests
            .clone()
    }

    fn response(&self, request: Value) -> Result<ScriptedResponse, ProviderError> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.requests.push(request);
        let response = state
            .answers
            .pop_front()
            .ok_or_else(|| ProviderError::new(ErrorClass::Protocol))?;
        if !(200..300).contains(&response.status) {
            let metadata = ResponseMetadata::from_headers(&response.headers);
            let body = match response.body {
                ScriptedBody::Json(body) => body,
                _ => Value::Null,
            };
            return Err(ProviderError::from_api(
                Some(response.status),
                &body,
                metadata,
            ));
        }
        Ok(response)
    }
}

fn body<T: serde::Serialize>(request: &T) -> Result<Value, ProviderError> {
    serde_json::to_value(request).map_err(|_| ProviderError::new(ErrorClass::InvalidRequest))
}

fn json_response<T: DeserializeOwned>(
    response: ScriptedResponse,
) -> Result<ProviderResponse<T>, ProviderError> {
    let metadata = ResponseMetadata::from_headers(&response.headers);
    let bad = || ProviderError::with_metadata(ErrorClass::Protocol, None, metadata.clone());
    let ScriptedBody::Json(value) = response.body else {
        return Err(bad());
    };
    let body = serde_json::from_value(value).map_err(|_| bad())?;
    Ok(ProviderResponse { body, metadata })
}

#[async_trait]
impl Provider for FakeProvider {
    fn id(&self) -> &'static str {
        "fake"
    }
    fn capabilities(&self) -> Capabilities {
        self.capabilities
    }

    async fn send(
        &self,
        request: &MessagesRequest,
    ) -> Result<ProviderResponse<MessageResponse>, ProviderError> {
        if request.stream || request.max_tokens > 16_000 {
            return collect(self.stream(request).await?).await;
        }
        let response: ProviderResponse<MessageResponse> =
            json_response(self.response(body(request)?)?)?;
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
        let mut request = request.clone();
        request.stream = true;
        let response = self.response(body(&request)?)?;
        let metadata = ResponseMetadata::from_headers(&response.headers);
        let ScriptedBody::Sse(events) = response.body else {
            return Err(ProviderError::with_metadata(
                ErrorClass::Protocol,
                None,
                metadata,
            ));
        };
        let source = stream::iter(events.into_iter().map(|event| Ok(Bytes::from(event))));
        Ok(sse::parse(source, metadata))
    }

    async fn batch_create(
        &self,
        request: &BatchRequest,
    ) -> Result<ProviderResponse<BatchResponse>, ProviderError> {
        json_response(self.response(body(&batch_params(request)?)?)?)
    }

    async fn batch_get(
        &self,
        _id: &BatchId,
    ) -> Result<ProviderResponse<BatchResponse>, ProviderError> {
        json_response(self.response(Value::Null)?)
    }

    async fn batch_results(&self, _results_url: &str) -> Result<BatchResultsStream, ProviderError> {
        let response = self.response(Value::Null)?;
        let metadata = ResponseMetadata::from_headers(&response.headers);
        let ScriptedBody::Jsonl(body) = response.body else {
            return Err(ProviderError::with_metadata(
                ErrorClass::Protocol,
                None,
                metadata,
            ));
        };
        Ok(jsonl(stream::iter(vec![Ok(Bytes::from(body))]), metadata))
    }

    async fn batch_cancel(
        &self,
        _id: &BatchId,
    ) -> Result<ProviderResponse<BatchResponse>, ProviderError> {
        json_response(self.response(Value::Null)?)
    }
}
