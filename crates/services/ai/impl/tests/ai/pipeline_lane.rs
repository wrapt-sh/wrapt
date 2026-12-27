#![allow(clippy::unwrap_used)]
use crate::pipeline_support;
use async_trait::async_trait;
use pipeline_support::*;
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::sync::Notify;
use wrapt_ai::{
    AiConfig, LaneConfig, NoopBodySink, OverrideSource, Provider,
    metrics::Metrics,
    provider::{
        BatchRequest, BatchResponse, BatchResultsStream, Capabilities, MessageResponse,
        MessagesRequest, ProviderError, ProviderResponse, ProviderStream,
    },
    testing::{FakeProvider, lane_waiters},
};
use wrapt_ai_api::{AiService, BatchId, Lane, RouteSpec};

struct Held {
    fake: FakeProvider,
    entered: Notify,
    release: Notify,
    in_flight: AtomicUsize,
    high: AtomicUsize,
    sent: AtomicUsize,
}
#[async_trait]
impl Provider for Held {
    fn id(&self) -> &'static str {
        "fake"
    }
    fn capabilities(&self) -> Capabilities {
        self.fake.capabilities()
    }
    async fn send(
        &self,
        request: &MessagesRequest,
    ) -> Result<ProviderResponse<MessageResponse>, ProviderError> {
        let n = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
        self.high.fetch_max(n, Ordering::SeqCst);
        if self.sent.fetch_add(1, Ordering::SeqCst) == 0 {
            self.entered.notify_one();
            self.release.notified().await;
        }
        let result = self.fake.send(request).await;
        self.in_flight.fetch_sub(1, Ordering::SeqCst);
        result
    }
    async fn stream(&self, r: &MessagesRequest) -> Result<ProviderStream, ProviderError> {
        self.fake.stream(r).await
    }
    async fn batch_create(
        &self,
        r: &BatchRequest,
    ) -> Result<ProviderResponse<BatchResponse>, ProviderError> {
        self.fake.batch_create(r).await
    }
    async fn batch_get(
        &self,
        id: &BatchId,
    ) -> Result<ProviderResponse<BatchResponse>, ProviderError> {
        self.fake.batch_get(id).await
    }
    async fn batch_results(&self, url: &str) -> Result<BatchResultsStream, ProviderError> {
        self.fake.batch_results(url).await
    }
    async fn batch_cancel(
        &self,
        id: &BatchId,
    ) -> Result<ProviderResponse<BatchResponse>, ProviderError> {
        self.fake.batch_cancel(id).await
    }
}
#[tokio::test]
async fn lane_one_holds_second_call_at_semaphore_until_first_answer_is_released() {
    for lane in [Lane::Interactive, Lane::Pipeline, Lane::Bulk] {
        let db = database().await;
        let p = Arc::new(Held {
            fake: FakeProvider::new(vec![answer("end_turn", "one"), answer("end_turn", "two")]),
            entered: Notify::new(),
            release: Notify::new(),
            in_flight: AtomicUsize::new(0),
            high: AtomicUsize::new(0),
            sent: AtomicUsize::new(0),
        });
        let (ai, r) = configured(
            &db,
            p.clone(),
            RouteSpec { lane, ..g3::ROUTE },
            OverrideSource::default(),
            Arc::new(NoopBodySink),
            Arc::new(Metrics::default()),
            AiConfig {
                lanes: LaneConfig {
                    interactive: 1,
                    pipeline: 1,
                    bulk: 1,
                },
                ..AiConfig::default()
            },
        );
        let first = tokio::spawn({
            let ai = ai.clone();
            async move { ai.call(&cx(), r, input()).await }
        });
        tokio::time::timeout(Duration::from_secs(5), p.entered.notified())
            .await
            .unwrap();
        let second = tokio::spawn({
            let ai = ai.clone();
            async move { ai.call(&cx(), r, input()).await }
        });
        tokio::time::timeout(Duration::from_secs(5), async {
            while lane_waiters(&ai, lane) != 1 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(p.sent.load(Ordering::SeqCst), 1);
        assert_eq!(p.high.load(Ordering::SeqCst), 1);
        p.release.notify_one();
        first.await.unwrap().unwrap();
        second.await.unwrap().unwrap();
        assert_eq!(p.sent.load(Ordering::SeqCst), 2);
        assert_eq!(p.high.load(Ordering::SeqCst), 1);
        db.close().await.unwrap();
    }
}
