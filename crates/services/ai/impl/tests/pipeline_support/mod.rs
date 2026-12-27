#![allow(dead_code, clippy::unwrap_used)]

pub(crate) use crate::g3_support as g3;
pub(crate) use crate::support as wire;
use http::HeaderMap;
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use wrapt_ai::{
    Ai, AiConfig, OverrideSource, PipelineOptions, Registry,
    body::{BodySink, NoopBodySink},
    metrics::Metrics,
    provider::Provider,
    testing::{FakeProvider, ScriptedResponse},
};
use wrapt_ai_api::{CallInput, RouteSpec};
use wrapt_core::Ctx;
use wrapt_testkit::{TestDb, manual_clock, user_ctx};

pub async fn database() -> TestDb {
    // The workspace plan: the ai migrations grant on the platform schemas (events, graph, jobs).
    TestDb::new().await.unwrap()
}
pub fn input() -> CallInput {
    CallInput {
        variables: json!({"query":"PROMPT_CANARY_fictional_219"})
            .as_object()
            .unwrap()
            .clone(),
        input_refs: vec!["N-7".into()],
        subject_ref: Some("T-4".into()),
        run_ref: Some("L-3/run-2".into()),
        thread_ref: Some("TH-8".into()),
        ..CallInput::default()
    }
}
pub fn cx() -> Ctx {
    user_ctx(manual_clock())
}
pub fn answer(stop: &str, text: &str) -> ScriptedResponse {
    let mut body = wire::message(stop);
    body["content"] = json!([{"type":"text", "text":text}]);
    ScriptedResponse::json(200, HeaderMap::new(), body)
}
pub fn error(status: u16, retry: &str) -> ScriptedResponse {
    let mut headers = HeaderMap::new();
    headers.insert("retry-after", retry.parse().unwrap());
    ScriptedResponse::json(
        status,
        headers,
        json!({"error":{"type":"api_error","message":"PRIVATE_provider_canary"}}),
    )
}
pub fn make(db: &TestDb, provider: Arc<dyn Provider>, spec: RouteSpec) -> (Ai, &'static RouteSpec) {
    configured(
        db,
        provider,
        spec,
        OverrideSource::default(),
        Arc::new(NoopBodySink),
        Arc::new(Metrics::default()),
        AiConfig::default(),
    )
}
/// Like [`make`], but registers the route with the given prompt set.
pub fn make_with_prompts(
    db: &TestDb,
    provider: Arc<dyn Provider>,
    spec: RouteSpec,
    prompts: wrapt_ai_api::PromptSet,
) -> (Ai, &'static RouteSpec) {
    let mut registration = g3::registration(spec);
    registration.prompts = prompts;
    let spec = registration.spec;
    let registry = Registry::build([registration], &provider.capabilities()).unwrap();
    (
        Ai::with_options(
            provider,
            registry,
            db.db().clone(),
            OverrideSource::default(),
            Arc::new(NoopBodySink),
            Arc::new(Metrics::default()),
            AiConfig::default(),
            PipelineOptions {
                retry_backoff_base: Duration::from_millis(1),
                gate_cache_ttl: Duration::ZERO,
            },
        ),
        spec,
    )
}
pub fn configured(
    db: &TestDb,
    provider: Arc<dyn Provider>,
    spec: RouteSpec,
    overrides: OverrideSource,
    sink: Arc<dyn BodySink>,
    metrics: Arc<Metrics>,
    config: AiConfig,
) -> (Ai, &'static RouteSpec) {
    let registration = g3::registration(spec);
    let spec = registration.spec;
    let registry = Registry::build([registration], &provider.capabilities()).unwrap();
    (
        Ai::with_options(
            provider,
            registry,
            db.db().clone(),
            overrides,
            sink,
            metrics,
            config,
            PipelineOptions {
                retry_backoff_base: Duration::from_millis(1),
                gate_cache_ttl: Duration::ZERO,
            },
        ),
        spec,
    )
}
pub async fn rows(db: &TestDb) -> Vec<Value> {
    sqlx::query_scalar("SELECT to_jsonb(c) FROM ai.call c ORDER BY created_at, id")
        .fetch_all(db.admin())
        .await
        .unwrap()
}
pub fn fake(answers: Vec<ScriptedResponse>) -> Arc<FakeProvider> {
    Arc::new(FakeProvider::new(answers))
}

/// Waits for the asynchronous timeout/cancellation finalizer, never for body storage.
pub async fn finished_rows(db: &TestDb) -> Vec<Value> {
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let records = rows(db).await;
            if !records.is_empty() && records.iter().all(|r| !r["finished_at"].is_null()) {
                return records;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap()
}
