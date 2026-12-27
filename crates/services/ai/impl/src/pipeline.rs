//! The policy, retry, attribution and cancellation pipeline shared by AI consumers.

use crate::{
    AiConfig, ROUTE_OVERRIDES, Registry, RouteOverrides,
    body::{BodyRecord, BodySink},
    gate::{Gate, lane_name, until},
    metrics::Metrics,
    overrides::{self, EffectiveRoute},
    provider::{
        ErrorClass, MessageResponse, MessagesRequest, Provider, ProviderError, ProviderResponse,
        ProviderStreamEvent, ResponseMetadata,
        wire::{Message, Role},
    },
    record::{self, CallRecord},
    request,
};
use async_trait::async_trait;
use futures_core::Stream;
use futures_util::StreamExt;
use serde_json::{Value, json};
use std::{
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
    time::Duration,
};
use tokio::{sync::mpsc, task::JoinHandle, time::Instant};
use tracing::{Instrument, instrument::WithSubscriber};
use wrapt_ai_api::{
    AgentInput, AgentOutcome, AiCallId, AiError, AiResult, AiService, AiStream, BatchId, BatchItem,
    BatchItemResult, BatchOriginals, BatchStatus, CallInput, Lane, LoopLimits, OnTruncated, Output,
    Provenance, RouteSpec, RouteStatus, StopReason, StreamEvent, Toolbelt,
};
use wrapt_core::{Ctx, principal::DataClass};
use wrapt_db::Db;
use wrapt_settings::Settings;

/// Overrides are read for each call, either from runtime settings or a fixed test value.
#[derive(Clone)]
pub enum OverrideSource {
    /// The shared, audited runtime-settings snapshot.
    Settings(Settings),
    /// Fixed overrides for tests and standalone composition.
    Fixed(RouteOverrides),
}
impl Default for OverrideSource {
    fn default() -> Self {
        Self::Fixed(RouteOverrides::default())
    }
}
impl OverrideSource {
    fn get(&self) -> RouteOverrides {
        match self {
            Self::Settings(settings) => settings.get(&ROUTE_OVERRIDES),
            Self::Fixed(value) => value.clone(),
        }
    }
}

/// Constructor-controlled timing seams. Production uses the defaults, never environment variables.
#[derive(Debug, Clone, Copy)]
pub struct PipelineOptions {
    /// Exponential backoff base (1 s, followed by 2 s, each with ±20% jitter).
    pub retry_backoff_base: Duration,
    /// Maximum age of a shared-gate read; clamped to at most one second.
    pub gate_cache_ttl: Duration,
}
impl Default for PipelineOptions {
    fn default() -> Self {
        Self {
            retry_backoff_base: Duration::from_secs(1),
            gate_cache_ttl: Duration::from_secs(1),
        }
    }
}

pub(crate) struct Inner {
    pub(crate) provider: Arc<dyn Provider>,
    pub(crate) registry: Registry,
    pub(crate) db: Db,
    pub(crate) overrides: OverrideSource,
    pub(crate) body_sink: Arc<dyn BodySink>,
    pub(crate) metrics: Arc<Metrics>,
    pub(crate) config: AiConfig,
    pub(crate) gate: Gate,
    options: PipelineOptions,
}

/// In-product AI service. Clones share lane permits, gate cache, settings and metrics.
/// Agent transcripts retain local `_wrapt_ai_classes` metadata for resume checks;
/// persist the messages unchanged. This metadata never enters provider requests.
#[derive(Clone)]
pub struct Ai {
    pub(crate) inner: Option<Arc<Inner>>,
}
impl Ai {
    /// Composes a configured provider and validated registry with production timing defaults.
    #[must_use]
    pub fn new(
        provider: Arc<dyn Provider>,
        registry: Registry,
        db: Db,
        overrides: OverrideSource,
        body_sink: Arc<dyn BodySink>,
        metrics: Arc<Metrics>,
        config: AiConfig,
    ) -> Self {
        Self::with_options(
            provider,
            registry,
            db,
            overrides,
            body_sink,
            metrics,
            config,
            PipelineOptions::default(),
        )
    }
    /// Composes the pipeline with explicit timing options for deterministic local tests.
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn with_options(
        provider: Arc<dyn Provider>,
        registry: Registry,
        db: Db,
        overrides: OverrideSource,
        body_sink: Arc<dyn BodySink>,
        metrics: Arc<Metrics>,
        config: AiConfig,
        options: PipelineOptions,
    ) -> Self {
        let gate = Gate::new(config.lanes, options.gate_cache_ttl);
        Self {
            inner: Some(Arc::new(Inner {
                provider,
                registry,
                db,
                overrides,
                body_sink,
                metrics,
                config,
                gate,
                options,
            })),
        }
    }
    /// Creates the no-key service. Every operation returns `NotConfigured` without IO.
    #[must_use]
    pub const fn disabled() -> Self {
        Self { inner: None }
    }
    /// An owned dyn-safe handle for consumers.
    #[must_use]
    pub fn service(&self) -> Arc<dyn AiService> {
        Arc::new(self.clone())
    }

    pub(crate) fn prepare(
        &self,
        route: &'static RouteSpec,
        input: CallInput,
    ) -> Result<Prepared, AiError> {
        self.prepare_with_history(route, input, None)
    }

    pub(crate) fn prepare_with_history(
        &self,
        route: &'static RouteSpec,
        input: CallInput,
        history: Option<&[Message]>,
    ) -> Result<Prepared, AiError> {
        let inner = self.inner.as_ref().ok_or(AiError::NotConfigured)?;
        let registered = inner.registry.lookup(route)?;
        let effective = self.resolve(route)?;
        for &class in &input.classes {
            if class == DataClass::Secrets || !effective.spec.allowed_classes.contains(&class) {
                return Err(AiError::ClassNotAllowed { class });
            }
        }
        let prompt = if history.is_some() {
            registered.prompt.for_resume()
        } else {
            registered
                .prompt
                .render(&input.variables)
                .map_err(|_| AiError::InvalidRequest)?
        };
        let request = request::build(
            &effective,
            &prompt,
            inner.config.anthropic.as_ref(),
            &[],
            history,
        )
        .map_err(|_| AiError::InvalidRequest)?
        .params;
        Ok(Prepared {
            registered: registered.spec,
            route: effective,
            request,
            input,
            reserved: None,
            batch: None,
            kind: "call",
        })
    }
    pub(crate) fn resolve(&self, route: &'static RouteSpec) -> Result<EffectiveRoute, AiError> {
        let inner = self.inner.as_ref().ok_or(AiError::NotConfigured)?;
        let registered = inner.registry.lookup(route)?;
        let overrides = inner.overrides.get();
        let effective = overrides::effective_with_metrics(
            registered.spec,
            overrides.0.get(registered.spec.id),
            &inner.provider.capabilities(),
            inner.provider.id(),
            &inner.metrics,
        )?;
        Ok(effective)
    }
}

pub(crate) struct Prepared {
    pub(crate) registered: &'static RouteSpec,
    pub(crate) route: EffectiveRoute,
    pub(crate) request: MessagesRequest,
    pub(crate) input: CallInput,
    pub(crate) reserved: Option<(AiCallId, wrapt_core::Timestamp)>,
    pub(crate) batch: Option<record::BatchAttribution>,
    pub(crate) kind: &'static str,
}

impl Prepared {
    pub(crate) fn record(&self, cx: &Ctx, kind: &'static str, stream: bool) -> CallRecord {
        let (id, created_at) = self.reserved.unwrap_or_else(|| (AiCallId::new(), cx.now()));
        let mut request = self.request.clone();
        if stream {
            request.stream = true;
        }
        let span = tracing::info_span!("gen_ai.chat",
            gen_ai.system="anthropic", gen_ai.operation.name="chat", gen_ai.request.model=request.model.id(),
            gen_ai.response.model=tracing::field::Empty, gen_ai.request.max_tokens=request.max_tokens,
            gen_ai.response.id=tracing::field::Empty,gen_ai.response.finish_reasons=tracing::field::Empty,
            gen_ai.usage.input_tokens=tracing::field::Empty, gen_ai.usage.output_tokens=tracing::field::Empty,
            wrapt.route=self.route.spec.id,wrapt.prompt_version=self.route.spec.prompt.version,
            wrapt.lane=lane_name(self.route.spec.lane), wrapt.stop_reason="",wrapt.refusal_category="",wrapt.ai_call_id=%id);
        CallRecord {
            id,
            created_at,
            route: self.route.spec,
            provider: self.route.provider.clone(),
            input: self.input.clone(),
            request,
            response: None,
            metadata: ResponseMetadata::default(),
            attempts: 0,
            kind,
            span,
            batch: self.batch.clone(),
        }
    }
}

/// A check run right before every provider attempt (after any rate-gate wait or retry backoff):
/// the agent loop's admission hook (`Toolbelt::admit`, ADR-0129). An error ends the request
/// before it is sent.
pub(crate) type BeforeSend<'a> =
    &'a (dyn Fn() -> futures_util::future::BoxFuture<'a, Result<(), AiError>> + Send + Sync);

pub(crate) struct RecordedTurn {
    pub(crate) response: Option<MessageResponse>,
    pub(crate) provenance: Option<Provenance>,
    pub(crate) persisted: bool,
    pub(crate) result: Result<(), AiError>,
}

impl Inner {
    /// Runs exactly one Messages turn through the same request machinery as call/stream.
    pub(crate) async fn turn<F>(
        self: &Arc<Self>,
        cx: &Ctx,
        prepared: &Prepared,
        kind: &'static str,
        deadline: Instant,
        before_send: Option<BeforeSend<'_>>,
        assess: F,
    ) -> RecordedTurn
    where
        F: FnOnce(&MessageResponse) -> Result<(), AiError> + Send,
    {
        let mut active = Active {
            inner: self.clone(),
            cx: cx.clone(),
            record: None,
            body_started: false,
            stream: StreamProgress::default(),
        };
        let mut provenance = None;
        let mut response = None;
        let mut persisted = false;
        let result = tokio::time::timeout_at(deadline, async {
            let sent = self
                .request(cx, prepared, kind, deadline, None, before_send, &mut active)
                .await;
            provenance = active.record.as_ref().map(CallRecord::provenance);
            let verdict = match sent {
                Ok(message) => {
                    let verdict = assess(&message);
                    response = Some(message);
                    verdict
                }
                Err(error) => Err(error),
            };
            active.finish(verdict.as_ref().err()).await?;
            persisted = true;
            verdict
        })
        .await;
        let result = match result {
            Ok(result) => result,
            Err(_) => {
                if provenance.is_none() {
                    provenance = active.record.as_ref().map(CallRecord::provenance);
                }
                active.detach(AiError::Timeout);
                Err(AiError::Timeout)
            }
        };
        RecordedTurn {
            response,
            provenance,
            persisted,
            result,
        }
    }

    pub(crate) fn value(
        &self,
        prepared: &Prepared,
        response: &MessageResponse,
    ) -> Result<Value, AiError> {
        match response.stop_reason.as_ref().ok_or(AiError::Internal)? {
            StopReason::Refusal => Err(AiError::Refused {
                category: response
                    .stop_details
                    .as_ref()
                    .and_then(|d| d.category.clone()),
            }),
            StopReason::MaxTokens => Err(AiError::Truncated {
                context_window: false,
            }),
            StopReason::ModelContextWindowExceeded => Err(AiError::Truncated {
                context_window: true,
            }),
            StopReason::EndTurn | StopReason::StopSequence | StopReason::Other(_) => {
                self.validate(prepared.registered, &prepared.route, response)
            }
            _ => Err(AiError::InvalidRequest),
        }
    }

    pub(crate) async fn bounded(
        self: Arc<Self>,
        cx: Ctx,
        prepared: Prepared,
        deadline: Instant,
        events: Option<mpsc::Sender<Result<StreamEvent, AiError>>>,
    ) -> Result<AiResult<Value>, AiError> {
        let mut active = Active {
            inner: self.clone(),
            cx: cx.clone(),
            record: None,
            body_started: false,
            stream: StreamProgress::default(),
        };
        let result = tokio::time::timeout_at(
            deadline,
            self.execute(&cx, prepared, deadline, events.as_ref(), &mut active),
        )
        .await;
        match result {
            Ok(result) => {
                active.finish(result.as_ref().err()).await?;
                result
            }
            Err(_) => {
                active.detach(AiError::Timeout);
                Err(AiError::Timeout)
            }
        }
    }

    async fn wait_gate(
        &self,
        cx: &Ctx,
        route: &EffectiveRoute,
        deadline: Instant,
    ) -> Result<(), AiError> {
        loop {
            let delay = self
                .gate
                .delay(
                    &self.db,
                    cx,
                    &route.provider,
                    route.spec.model.id(),
                    route.spec.lane,
                )
                .await?;
            if delay.is_zero() {
                return Ok(());
            }
            self.metrics
                .rate_limited(route.spec.model.id(), lane_name(route.spec.lane));
            if route.spec.lane != Lane::Interactive || !fits(deadline, delay) {
                return Err(AiError::RateLimited { retry_after: delay });
            }
            tokio::time::sleep(delay).await;
        }
    }

    async fn execute(
        &self,
        cx: &Ctx,
        mut p: Prepared,
        deadline: Instant,
        events: Option<&mpsc::Sender<Result<StreamEvent, AiError>>>,
        active: &mut Active,
    ) -> Result<AiResult<Value>, AiError> {
        let original = p.request.clone();
        let mut kind = p.kind;
        let mut schema_retried = false;
        let mut truncation_retried = false;
        let mut continuations = 0;
        loop {
            let result = self
                .request(cx, &p, kind, deadline, events, None, active)
                .await;
            let response = match result {
                Ok(response) => response,
                Err(error) => {
                    active.finish(Some(&error)).await?;
                    return Err(error);
                }
            };
            let reason = response.stop_reason.clone().ok_or(AiError::Internal)?;
            let mut retry = None;
            let value = match reason {
                StopReason::Refusal => Err(AiError::Refused {
                    category: response
                        .stop_details
                        .as_ref()
                        .and_then(|d| d.category.clone()),
                }),
                StopReason::ModelContextWindowExceeded => Err(AiError::Truncated {
                    context_window: true,
                }),
                StopReason::MaxTokens => {
                    if let OnTruncated::RetryOnce { max_tokens } = p.route.spec.on_truncated
                        && !truncation_retried
                    {
                        truncation_retried = true;
                        p.request = original.clone();
                        p.request.max_tokens = max_tokens;
                        p.request.stream = max_tokens > request::STREAM_THRESHOLD;
                        retry = Some("truncation_retry");
                    }
                    Err(AiError::Truncated {
                        context_window: false,
                    })
                }
                StopReason::PauseTurn => {
                    if continuations < 3 {
                        continuations += 1;
                        p.request.messages.push(echo(&response));
                        retry = Some("continuation");
                    }
                    Err(AiError::InvalidRequest)
                }
                StopReason::ToolUse => Err(AiError::InvalidRequest),
                StopReason::EndTurn | StopReason::StopSequence | StopReason::Other(_) => {
                    let value = self.validate(p.registered, &p.route, &response);
                    if let Err(AiError::SchemaInvalid { errors }) = &value
                        && !schema_retried
                    {
                        schema_retried = true;
                        p.request.messages.push(echo(&response));
                        let instructions = format!(
                            "Return JSON that satisfies these schema paths and keywords:\n{}",
                            errors.join("\n")
                        );
                        p.request.messages.push(Message {
                            role: Role::User,
                            content: vec![json!({"type": "text", "text": instructions})],
                        });
                        retry = Some("schema_retry");
                    }
                    value
                }
            };
            let provenance = {
                let r = active.record.as_ref().ok_or(AiError::Internal)?;
                Provenance {
                    ai_call_id: r.id,
                    model: p.request.model.id().into(),
                    prompt_id: p.route.spec.prompt.id.into(),
                    prompt_version: p.route.spec.prompt.version,
                    input_refs: p.input.input_refs.clone(),
                    created_at: r.created_at,
                }
            };
            // A paused server-tool turn is a successful request when it can be continued.
            let error = if retry == Some("continuation") {
                None
            } else {
                value.as_ref().err()
            };
            active.finish(error).await?;
            if let Some(next) = retry {
                if next != "continuation" {
                    active.stream.restart();
                }
                // Only the initial rerun has a pre-reserved call row. Policy retries
                // are new Messages requests, with their own ids and the same batch tags.
                p.reserved = None;
                kind = next;
                continue;
            }
            return value.map(|value| AiResult {
                value,
                provenance,
                usage: response.usage.tokens(),
                stop_reason: reason,
                served_model: response.model,
            });
        }
    }

    pub(crate) fn validate(
        &self,
        registered: &'static RouteSpec,
        route: &EffectiveRoute,
        response: &MessageResponse,
    ) -> Result<Value, AiError> {
        let text = response.text();
        if matches!(route.spec.output, Output::Text) {
            return Ok(Value::String(text));
        }
        let value = serde_json::from_str(&text).map_err(|_| AiError::SchemaInvalid {
            errors: vec!["/: json".into()],
        })?;
        let validator = self
            .registry
            .lookup(registered)?
            .validator
            .as_ref()
            .ok_or(AiError::Internal)?;
        validator
            .validate(&value)
            .map_err(|errors| AiError::SchemaInvalid { errors })?;
        Ok(value)
    }

    #[allow(clippy::too_many_arguments)]
    async fn request(
        &self,
        cx: &Ctx,
        p: &Prepared,
        kind: &'static str,
        deadline: Instant,
        events: Option<&mpsc::Sender<Result<StreamEvent, AiError>>>,
        before_send: Option<BeforeSend<'_>>,
        active: &mut Active,
    ) -> Result<MessageResponse, AiError> {
        let _permit = if p.reserved.is_none() {
            let permit = self.gate.permit(p.route.spec.lane).await?;
            self.wait_gate(cx, &p.route, deadline).await?;
            Some(permit)
        } else {
            None
        };
        active.body_started = false;
        active.record = Some(p.record(cx, kind, events.is_some()));
        let span = active
            .record
            .as_ref()
            .ok_or(AiError::Internal)?
            .span
            .clone();
        let r = active.record.as_ref().ok_or(AiError::Internal)?;
        if p.reserved.is_none() {
            record::insert(&self.db, cx, r).await?;
        }
        let _reserved_permit = if p.reserved.is_some() {
            let permit = self.gate.permit(p.route.spec.lane).await?;
            self.wait_gate(cx, &p.route, deadline).await?;
            Some(permit)
        } else {
            None
        };
        self.send_attempts(cx, p, deadline, events, before_send, active)
            .instrument(span)
            .await
    }

    async fn send_attempts(
        &self,
        cx: &Ctx,
        p: &Prepared,
        deadline: Instant,
        events: Option<&mpsc::Sender<Result<StreamEvent, AiError>>>,
        before_send: Option<BeforeSend<'_>>,
        active: &mut Active,
    ) -> Result<MessageResponse, AiError> {
        let mut transient_retries = 0;
        let mut rate_retries = 0;
        loop {
            self.wait_gate(cx, &p.route, deadline).await?;
            // After any wait, right before the attempt: a refusal sends nothing (ADR-0129).
            if let Some(check) = before_send {
                check().await?;
            }
            let r = active.record.as_mut().ok_or(AiError::Internal)?;
            record::attempt(&self.db, cx, r).await?;
            let result = self
                .send(cx, &p.route, &r.request, events, &mut active.stream)
                .await;
            match result {
                Ok(response) => {
                    r.metadata = response.metadata;
                    r.response = Some(response.body.clone());
                    return Ok(response.body);
                }
                Err(SendError::Local(error)) => return Err(error),
                Err(SendError::Provider(error)) => {
                    r.metadata = error_metadata(&error);
                    let limited = error.class == ErrorClass::RateLimited && !error.spend_limit;
                    let delay = error.retry_after.unwrap_or(Duration::from_secs(30));
                    self.gate
                        .update(
                            &self.db,
                            cx,
                            &p.route.provider,
                            p.route.spec.model.id(),
                            &r.metadata,
                            limited.then_some(delay),
                        )
                        .await?;
                    if error.spend_limit {
                        return Err(AiError::SpendLimit);
                    }
                    if limited {
                        self.metrics
                            .rate_limited(p.route.spec.model.id(), lane_name(p.route.spec.lane));
                        if p.route.spec.lane != Lane::Interactive
                            || rate_retries >= 2
                            || !fits(deadline, delay)
                        {
                            return Err(AiError::RateLimited { retry_after: delay });
                        }
                        rate_retries += 1;
                        tokio::time::sleep(delay).await;
                        active.stream.restart();
                        continue;
                    }
                    if matches!(
                        error.class,
                        ErrorClass::Overloaded | ErrorClass::Unavailable | ErrorClass::Transport
                    ) {
                        if transient_retries < 2 {
                            let factor =
                                2_f64.powi(transient_retries) * (0.8 + fastrand::f64() * 0.4);
                            let delay = self.options.retry_backoff_base.mul_f64(factor);
                            transient_retries += 1;
                            tokio::time::sleep(delay).await;
                            active.stream.restart();
                            continue;
                        }
                        return Err(if error.class == ErrorClass::Overloaded {
                            AiError::Overloaded {
                                retry_after: Duration::from_secs(30),
                            }
                        } else {
                            AiError::Unavailable
                        });
                    }
                    return Err(error.into_ai_error());
                }
            }
        }
    }

    async fn send(
        &self,
        cx: &Ctx,
        route: &EffectiveRoute,
        request: &MessagesRequest,
        events: Option<&mpsc::Sender<Result<StreamEvent, AiError>>>,
        progress: &mut StreamProgress,
    ) -> Result<ProviderResponse<MessageResponse>, SendError> {
        if !request.stream {
            let response = self
                .provider
                .send(request)
                .await
                .map_err(SendError::Provider)?;
            self.gate
                .update(
                    &self.db,
                    cx,
                    &route.provider,
                    route.spec.model.id(),
                    &response.metadata,
                    None,
                )
                .await
                .map_err(SendError::Local)?;
            return Ok(response);
        }
        progress.begin(events).await.map_err(SendError::Local)?;
        let mut upstream = self
            .provider
            .stream(request)
            .await
            .map_err(SendError::Provider)?;
        let metadata = upstream.metadata.clone();
        self.gate
            .update(
                &self.db,
                cx,
                &route.provider,
                route.spec.model.id(),
                &metadata,
                None,
            )
            .await
            .map_err(SendError::Local)?;
        while let Some(event) = upstream.next().await {
            match event.map_err(SendError::Provider)? {
                ProviderStreamEvent::TextDelta(text) => {
                    if let Some(events) = events {
                        events
                            .send(Ok(StreamEvent::TextDelta(text)))
                            .await
                            .map_err(|_| SendError::Local(AiError::Cancelled))?;
                        progress.forwarded_text = true;
                    }
                }
                ProviderStreamEvent::Done(body) => {
                    return Ok(ProviderResponse {
                        body: *body,
                        metadata,
                    });
                }
            }
        }
        Err(SendError::Local(AiError::Internal))
    }
}

enum SendError {
    Provider(ProviderError),
    Local(AiError),
}
fn error_metadata(e: &ProviderError) -> ResponseMetadata {
    ResponseMetadata {
        retry_after: e.retry_after,
        rate_limits: (*e.rate_limits).clone(),
        request_id: e.request_id.clone(),
    }
}
fn fits(deadline: Instant, delay: Duration) -> bool {
    deadline
        .checked_duration_since(Instant::now())
        .is_some_and(|remaining| delay < remaining)
}
pub(crate) fn deadline(cx: &Ctx, timeout: Duration) -> Instant {
    let budget = cx
        .deadline()
        .map_or(timeout, |d| timeout.min(until(cx.now(), d)));
    Instant::now() + budget
}

/// Copies the assistant turn and applies D7's fallback echo exception.
pub(crate) fn echo(response: &MessageResponse) -> Message {
    let last = response
        .content
        .iter()
        .rposition(|b| b["type"] == "fallback");
    let content = response
        .content
        .iter()
        .enumerate()
        .filter(|(i, b)| {
            if last.is_none_or(|last| *i >= last) {
                return true;
            }
            match b["type"].as_str() {
                Some("thinking" | "redacted_thinking" | "tool_use") => false,
                Some("server_tool_use") => response.content.iter().any(|result| {
                    result
                        .get("tool_use_id")
                        .is_some_and(|id| Some(id) == b.get("id"))
                }),
                _ => true,
            }
        })
        .map(|(_, b)| b.clone())
        .collect();
    Message {
        role: Role::Assistant,
        content,
    }
}

struct Active {
    inner: Arc<Inner>,
    cx: Ctx,
    record: Option<CallRecord>,
    body_started: bool,
    stream: StreamProgress,
}

#[derive(Default)]
struct StreamProgress {
    forwarded_text: bool,
    reset_pending: bool,
}
impl StreamProgress {
    fn restart(&mut self) {
        self.reset_pending |= std::mem::take(&mut self.forwarded_text);
    }

    async fn begin(
        &mut self,
        events: Option<&mpsc::Sender<Result<StreamEvent, AiError>>>,
    ) -> Result<(), AiError> {
        if self.reset_pending {
            if let Some(events) = events {
                events
                    .send(Ok(StreamEvent::Reset))
                    .await
                    .map_err(|_| AiError::Cancelled)?;
            }
            self.reset_pending = false;
        }
        Ok(())
    }
}

impl Active {
    async fn finish(&mut self, error: Option<&AiError>) -> Result<(), AiError> {
        let Some(r) = self.record.as_ref() else {
            return Ok(());
        };
        // Leave the guard armed while storage is pending. The whole-call deadline can then
        // cancel a stalled sink and finish this row as timeout without starting the sink again.
        if !self.body_started {
            self.body_started = true;
            store_body(&self.inner, r, error).await;
        }
        complete(&self.inner, &self.cx, r, error).await?;
        self.record = None;
        Ok(())
    }

    fn detach(&mut self, error: AiError) {
        let Some(record) = self.record.take() else {
            return;
        };
        let inner = self.inner.clone();
        let cx = self.cx.clone();
        let body_started = self.body_started;
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let finalizer = async move {
                // Durable cancellation/timeout is independent of body-storage availability.
                if complete(&inner, &cx, &record, Some(&error)).await.is_err() {
                    tracing::error!(ai_call_id=%record.id, code=error.code(), "AI finalization failed");
                }
                if !body_started {
                    let storage = store_body(&inner, &record, Some(&error));
                    if tokio::time::timeout(record.route.timeout, storage)
                        .await
                        .is_err()
                    {
                        tracing::error!(ai_call_id=%record.id, "AI body storage timed out");
                    }
                } else {
                    tracing::debug!(ai_call_id=%record.id, "AI body storage was interrupted by call termination");
                }
            };
            runtime.spawn(finalizer.with_current_subscriber());
        }
    }
}
impl Drop for Active {
    fn drop(&mut self) {
        self.detach(AiError::Cancelled);
    }
}

pub(crate) async fn store_body(inner: &Inner, r: &CallRecord, error: Option<&AiError>) {
    let Ok(request) = serde_json::to_value(&r.request) else {
        tracing::error!(ai_call_id=%r.id, "AI body serialization failed");
        return;
    };
    let body = BodyRecord {
        ai_call_id: r.id,
        route: r.route.id.into(),
        data_classes: r.input.classes.clone(),
        request,
        response: record::response_body(r, error),
    };
    if inner.body_sink.store(body).await.is_err() {
        tracing::error!(ai_call_id=%r.id,route=r.route.id,"AI body storage failed");
    }
}

async fn complete(
    inner: &Inner,
    cx: &Ctx,
    r: &CallRecord,
    error: Option<&AiError>,
) -> Result<(), AiError> {
    let saved = record::finish(&inner.db, cx, r, error).await;
    record_metrics(inner, cx, r, error);
    saved
}

pub(crate) fn record_metrics(inner: &Inner, cx: &Ctx, r: &CallRecord, error: Option<&AiError>) {
    let response = r.response.as_ref();
    let usage = response.map(|r| r.usage.tokens()).unwrap_or_default();
    let reason = response
        .and_then(|r| r.stop_reason.as_ref())
        .map_or("", StopReason::as_str);
    let category = response
        .and_then(|r| r.stop_details.as_ref())
        .and_then(|d| d.category.as_deref());
    if let Some(response) = response {
        r.span.record("gen_ai.response.model", &response.model);
        r.span.record("gen_ai.response.id", &response.id);
        r.span.record("gen_ai.response.finish_reasons", reason);
    }
    r.span
        .record("gen_ai.usage.input_tokens", usage.input_tokens);
    r.span
        .record("gen_ai.usage.output_tokens", usage.output_tokens);
    r.span.record("wrapt.stop_reason", reason);
    r.span
        .record("wrapt.refusal_category", category.unwrap_or(""));
    let outcome = error.map_or("succeeded", AiError::code);
    inner.metrics.completed(
        r.route.id,
        r.request.model.id(),
        outcome,
        usage,
        category,
        until(r.created_at, cx.now()).as_secs_f64(),
    );
}

struct ConsumerStream {
    receiver: mpsc::Receiver<Result<StreamEvent, AiError>>,
    task: JoinHandle<()>,
}
impl Stream for ConsumerStream {
    type Item = Result<StreamEvent, AiError>;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.receiver.poll_recv(cx)
    }
}
impl Drop for ConsumerStream {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[async_trait]
impl AiService for Ai {
    fn route_status(&self, route_id: &str) -> RouteStatus {
        let Some(inner) = self.inner.as_ref() else {
            return RouteStatus::NotConfigured;
        };
        if !inner.registry.contains(route_id) {
            return RouteStatus::NotConfigured;
        }
        if inner
            .overrides
            .get()
            .0
            .get(route_id)
            .is_some_and(|entry| entry.disabled)
        {
            return RouteStatus::Disabled;
        }
        RouteStatus::Ready
    }
    async fn call(
        &self,
        cx: &Ctx,
        route: &'static RouteSpec,
        input: CallInput,
    ) -> Result<AiResult<Value>, AiError> {
        let prepared = self.prepare(route, input)?;
        let deadline = deadline(cx, prepared.route.spec.timeout);
        self.inner
            .as_ref()
            .ok_or(AiError::NotConfigured)?
            .clone()
            .bounded(cx.clone(), prepared, deadline, None)
            .await
    }
    async fn stream(
        &self,
        cx: &Ctx,
        route: &'static RouteSpec,
        input: CallInput,
    ) -> Result<AiStream, AiError> {
        let prepared = self.prepare(route, input)?;
        let deadline = deadline(cx, prepared.route.spec.timeout);
        let inner = self.inner.as_ref().ok_or(AiError::NotConfigured)?.clone();
        let cx = cx.clone();
        let (sender, receiver) = mpsc::channel(1);
        let task = tokio::spawn(
            async move {
                let result = inner
                    .bounded(cx, prepared, deadline, Some(sender.clone()))
                    .await;
                // G1's AiStream carries errors in Item::Err; Done contains successful results only.
                let _ = sender.send(result.map(StreamEvent::Done)).await;
            }
            .with_current_subscriber(),
        );
        Ok(Box::pin(ConsumerStream { receiver, task }))
    }
    async fn agent_loop(
        &self,
        cx: &Ctx,
        route: &'static RouteSpec,
        toolbelt: &dyn Toolbelt,
        limits: LoopLimits,
        input: AgentInput,
    ) -> Result<AgentOutcome, AiError> {
        crate::agent::run(self, cx, route, toolbelt, limits, input).await
    }
    async fn batch_submit(
        &self,
        cx: &Ctx,
        route: &'static RouteSpec,
        items: Vec<BatchItem>,
    ) -> Result<BatchId, AiError> {
        crate::batch::submit(self, cx, route, items).await
    }
    async fn batch_status(&self, cx: &Ctx, batch: &BatchId) -> Result<BatchStatus, AiError> {
        crate::batch::status(self, cx, batch).await
    }
    async fn batch_results(
        &self,
        cx: &Ctx,
        route: &'static RouteSpec,
        batch: &BatchId,
        originals: &dyn BatchOriginals,
    ) -> Result<Vec<BatchItemResult>, AiError> {
        crate::batch::results(self, cx, route, batch, originals).await
    }
    async fn batch_cancel(&self, cx: &Ctx, batch: &BatchId) -> Result<(), AiError> {
        crate::batch::cancel(self, cx, batch).await
    }
}
