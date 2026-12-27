//! AI service registration and the files/MCP adapters owned by the composition root (SV5).

use std::sync::Arc;

use async_trait::async_trait;
use wrapt_ai::{Ai, AiConfig, AnthropicProvider, BodyRecord, BodySink, BodySinkError, Registry};
use wrapt_ai_api::{AiService, WebSearch};
use wrapt_core::Ctx;
use wrapt_core::time::Clock;
use wrapt_db::Db;
use wrapt_files::ObjectStore;
use wrapt_mcp::{SearchBackend, SearchError, SearchHit};
use wrapt_settings::Settings;

use crate::{AppBuilder, BuildError, FilesHandle};

/// The configured AI service (or its disabled implementation), shared with consumers.
#[derive(Clone)]
pub struct AiHandle {
    ai: Ai,
    configured: bool,
}

impl std::fmt::Debug for AiHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AiHandle")
            .field("configured", &self.configured)
            .finish_non_exhaustive()
    }
}

impl AiHandle {
    /// The in-product model API, returning `NotConfigured` when no key is available.
    #[must_use]
    pub fn service(&self) -> Arc<dyn AiService> {
        self.ai.service()
    }

    /// Whether a provider key is configured (the in-product model API is not the disabled one).
    #[must_use]
    pub fn is_configured(&self) -> bool {
        self.configured
    }

    /// The built-in web-search API. MCP applies the caller's egress policy before calling it.
    #[must_use]
    pub fn web_search(&self) -> Arc<dyn WebSearch> {
        Arc::new(self.ai.clone())
    }

    pub(crate) fn search_backend(&self) -> Option<Arc<dyn SearchBackend>> {
        self.configured
            .then(|| Arc::new(AiSearch(self.web_search())) as Arc<dyn SearchBackend>)
    }
}

pub(crate) fn register(app: &mut AppBuilder) {
    app.service(wrapt_ai_api::SERVICE, wrapt_ai::SCHEMA)
        .migrations(wrapt_ai::migrator_spec())
        .setting(wrapt_ai::route_overrides_spec())
        .ai_route(
            &wrapt_ai::web_search::WEB_SEARCH_ROUTE,
            wrapt_ai::web_search::PROMPTS,
        );
    app.privacy_with(|p| {
        wrapt_ai::privacy_entry(
            Arc::new(wrapt_ai::AiPrivacy::new(p.db.clone())),
            p.retention.ai_call_days,
        )
    });
}

pub(crate) async fn build(
    config: AiConfig,
    registry: Registry,
    db: Db,
    settings: Settings,
    files: &FilesHandle,
    clock: Arc<dyn Clock>,
    provision: bool,
) -> Result<AiHandle, BuildError> {
    // Registered whatever the provisioning or the key says: the move's inventory (OV4f D4).
    llm_logs_bucket(files);
    let provider = match config.anthropic.as_ref() {
        Some(anthropic) if config.anthropic_configured() => AnthropicProvider::new(anthropic)
            .map_err(|_| BuildError::Registration {
                problems: vec!["the AI provider cannot start; check [ai.anthropic]".into()],
            })?,
        _ => {
            tracing::info!("AI is disabled: no Anthropic key is configured");
            return Ok(AiHandle {
                ai: Ai::disabled(),
                configured: false,
            });
        }
    };
    let body_sink = body_sink(files, clock, provision).await;
    Ok(AiHandle {
        ai: Ai::new(
            Arc::new(provider),
            registry,
            db,
            wrapt_ai::OverrideSource::Settings(settings),
            body_sink,
            Arc::new(wrapt_ai::metrics::Metrics::default()),
            config,
        ),
        configured: true,
    })
}

/// The bucket of the LLM logs, registered in the move's inventory.
fn llm_logs_bucket(files: &FilesHandle) -> String {
    let bucket = crate::relocation::storage::bucket_name(
        &files.config.bucket_prefix,
        crate::relocation::storage::suffix::LLM_LOGS,
    );
    files.inventory.register(&bucket);
    bucket
}

async fn body_sink(
    files: &FilesHandle,
    clock: Arc<dyn Clock>,
    provision: bool,
) -> Arc<dyn BodySink> {
    let bucket = llm_logs_bucket(files);
    if !files.store.is_available() {
        tracing::info!("AI bodies are not kept: no files store is available");
        return Arc::new(wrapt_ai::NoopBodySink);
    }
    if files.config.provisions_buckets(provision) {
        let outcome = tokio::time::timeout(
            crate::wiring::BUCKET_SETUP_TIMEOUT,
            files.store.ensure_expiring_bucket(&bucket, 30),
        )
        .await;
        if !matches!(outcome, Ok(Ok(()))) {
            tracing::warn!("AI log bucket could not be set up; bodies are not kept this run");
            return Arc::new(wrapt_ai::NoopBodySink);
        }
    }
    Arc::new(LogBodies {
        store: files.store.clone(),
        bucket,
        clock,
    })
}

struct LogBodies {
    store: Arc<dyn ObjectStore>,
    bucket: String,
    clock: Arc<dyn Clock>,
}

#[async_trait]
impl BodySink for LogBodies {
    async fn store(&self, record: BodyRecord) -> Result<(), BodySinkError> {
        let date = self.clock.now().as_jiff().strftime("%Y/%m/%d").to_string();
        let key = format!("calls/{date}/{}.json", record.ai_call_id);
        let bytes = serde_json::to_vec(&record).map_err(|_| BodySinkError)?;
        self.store
            .put_object(&self.bucket, &key, "application/json", bytes)
            .await
            .map_err(|_| BodySinkError)
    }
}

struct AiSearch(Arc<dyn WebSearch>);

#[async_trait]
impl SearchBackend for AiSearch {
    async fn search(
        &self,
        cx: &Ctx,
        query: &str,
        limit: usize,
    ) -> Result<Vec<SearchHit>, SearchError> {
        self.0
            .search(cx, query, limit)
            .await
            .map(|hits| {
                hits.into_iter()
                    .map(|hit| SearchHit {
                        title: hit.title,
                        url: hit.url,
                        snippet: hit.snippet,
                        age: hit.age,
                    })
                    .collect()
            })
            .map_err(|error| SearchError(error.code().to_owned()))
    }
}
