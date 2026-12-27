#![allow(clippy::unwrap_used)]
use crate::pipeline_support;
use futures_core::future::BoxFuture;
use pipeline_support::*;
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use wrapt_ai::{
    Ai, AiConfig, NoopBodySink, OverrideSource, PipelineOptions, Registry, metrics::Metrics,
};
use wrapt_ai_api::{AiService, Lane, Retry, RouteSpec};
use wrapt_core::{Ctx, time::Clock};
use wrapt_db::Tx;
use wrapt_jobs::{Generation, Jobs, Next, StepCx, StepError, Workflow};
use wrapt_testkit::{
    TestDb,
    jobs::{DrainOptions, drain_until_idle, jobs_of_kind},
};

struct Flow {
    ai: Ai,
    route: &'static RouteSpec,
}
impl Workflow for Flow {
    const KIND: &'static str = "widgets.ai_snooze";
    const VERSION: u32 = 1;
    const SCHEMA: wrapt_db::Schema = wrapt_fixture_widgets::SCHEMA;
    const START: &'static str = "call";
    const STEPS: &'static [&'static str] = &["call"];
    const TIMEOUT: Duration = Duration::from_secs(30);
    type Data = Value;
    fn queue(&self, _: &str) -> &'static str {
        "default"
    }
    fn step<'a>(
        &'a self,
        _: &'a str,
        cx: &'a mut StepCx<Value>,
    ) -> BoxFuture<'a, Result<Next, StepError>> {
        Box::pin(async move {
            self.ai
                .call(cx.ctx(), self.route, input())
                .await
                .map_err(|err| match err.retry() {
                    Retry::After(d) => StepError::Snooze(d),
                    Retry::Backoff => StepError::retryable(err.code()),
                    Retry::Never => StepError::permanent(err.code(), err.to_string()),
                })?;
            let now = cx.ctx().now();
            wrapt_fixture_widgets::insert(cx.tx().await?, "AI finished", None, now)
                .await
                .map_err(|_| StepError::retryable("fixture write failed"))?;
            Ok(Next::Complete)
        })
    }
}
#[tokio::test]
async fn provider_rate_limit_snoozes_workflow_without_an_attempt_then_next_drain_succeeds() {
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{method, path},
    };
    let test = TestDb::new().await.unwrap();
    let clock = wrapt_testkit::manual_clock();
    let cx = wrapt_testkit::user_ctx(clock.clone());
    let db = test.db().with_statement_timeout(Duration::from_secs(60));
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(
            ResponseTemplate::new(429)
                .insert_header("retry-after", "7")
                .set_body_json(
                    json!({"error":{"type":"rate_limit_error","message":"fictional limit"}}),
                ),
        )
        .up_to_n_times(1)
        .mount(&server)
        .await;
    let registration = g3::registration(RouteSpec {
        lane: Lane::Pipeline,
        ..g3::ROUTE
    });
    let route = registration.spec;
    let provider = Arc::new(wire::provider(&server.uri()));
    let registry = Registry::build([registration], &g3::CAPS).unwrap();
    let ai = Ai::with_options(
        provider,
        registry,
        db.clone(),
        OverrideSource::default(),
        Arc::new(NoopBodySink),
        Arc::new(Metrics::default()),
        AiConfig::default(),
        PipelineOptions {
            gate_cache_ttl: Duration::ZERO,
            ..PipelineOptions::default()
        },
    );
    let jobs = Jobs::builder(clock.clone())
        .workflow(Arc::new(Flow { ai, route }))
        .build()
        .unwrap();
    jobs.sync(
        &db,
        &Ctx::system("test-deploy", clock.clone()),
        Generation(1),
    )
    .await
    .unwrap();
    let mut tx = Tx::begin(&db, wrapt_fixture_widgets::SCHEMA, &cx)
        .await
        .unwrap();
    let run = jobs
        .workflows()
        .start::<Flow>(&mut tx, "W-1", &json!({}))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let before = jobs_of_kind(&jobs, &db, Flow::KIND).await.unwrap();
    assert_eq!(before.len(), 1);
    let drained = drain_until_idle(&jobs, &db, DrainOptions::new())
        .await
        .unwrap();
    assert_eq!(drained.snoozed, 1);
    assert_eq!(drained.retried, 0);
    let snoozed = jobs_of_kind(&jobs, &db, Flow::KIND).await.unwrap();
    assert_eq!(snoozed[0].attempt, before[0].attempt);
    assert_eq!(
        snoozed[0].run_at.as_microsecond(),
        clock.now().as_microsecond() + 7_000_000
    );
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(ResponseTemplate::new(200).set_body_json(wire::message("end_turn")))
        .mount(&server)
        .await;
    clock.advance(jiff::SignedDuration::from_secs(7));
    let drained = drain_until_idle(&jobs, &db, DrainOptions::new())
        .await
        .unwrap();
    assert_eq!(drained.completed, 1);
    assert!(drained.pending.is_empty());
    let state: String = sqlx::query_scalar("SELECT state FROM jobs.workflow_run WHERE id=$1")
        .bind(run.as_uuid())
        .fetch_one(test.admin())
        .await
        .unwrap();
    assert_eq!(state, "completed");
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM fx_widgets.widget")
        .fetch_one(test.admin())
        .await
        .unwrap();
    assert_eq!(count, 1);
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
    test.close().await.unwrap();
}
