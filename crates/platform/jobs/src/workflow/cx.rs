//! A step's data and lazy module-role transaction (SV9 D10, D11).

use tokio_util::sync::CancellationToken;
use wrapt_core::Ctx;
use wrapt_core::time::Timestamp;
use wrapt_db::{Db, Schema, Tx};

use super::{RunId, Signal, StepError};

/// Stored run metadata for one attempt, supplied by the step engine.
pub(crate) struct StepInfo {
    pub(crate) run_id: RunId,
    pub(crate) kind: String,
    pub(crate) version: u32,
    pub(crate) subject_ref: String,
    pub(crate) step: String,
    pub(crate) seq: u64,
    pub(crate) attempt: u32,
    pub(crate) deadline: Option<Timestamp>,
}

/// What one workflow step sees. Its transaction begins only on the first [`tx`](Self::tx)
/// call, so external work can finish before a database connection is held.
pub struct StepCx<D> {
    db: Db,
    schema: Schema,
    ctx: Ctx,
    info: StepInfo,
    data: D,
    signal: Option<Signal>,
    cancelled: CancellationToken,
    idempotency_key: String,
    pub(crate) transaction: Option<Tx>,
}

impl<D> StepCx<D> {
    // G2 constructs the context after loading and locking the run.
    #[allow(dead_code)]
    pub(crate) fn new(
        db: Db,
        schema: Schema,
        ctx: Ctx,
        info: StepInfo,
        data: D,
        signal: Option<Signal>,
        cancelled: CancellationToken,
    ) -> Self {
        let idempotency_key = format!("{}:{}:{}", info.run_id, info.step, info.seq);
        Self {
            db,
            schema,
            ctx,
            info,
            data,
            signal,
            cancelled,
            idempotency_key,
            transaction: None,
        }
    }

    /// The durable run's id.
    #[must_use]
    pub fn run_id(&self) -> RunId {
        self.info.run_id
    }

    /// The workflow's kind.
    #[must_use]
    pub fn kind(&self) -> &str {
        &self.info.kind
    }

    /// The version stored when the run started.
    #[must_use]
    pub fn version(&self) -> u32 {
        self.info.version
    }

    /// The subject the module supplied when starting the run.
    #[must_use]
    pub fn subject_ref(&self) -> &str {
        &self.info.subject_ref
    }

    /// The stable name of the step being attempted.
    #[must_use]
    pub fn step(&self) -> &str {
        &self.info.step
    }

    /// This step's sequence number, counting from 1.
    #[must_use]
    pub fn seq(&self) -> u64 {
        self.info.seq
    }

    /// This job attempt's number, counting from 1.
    #[must_use]
    pub fn attempt(&self) -> u32 {
        self.info.attempt
    }

    /// The actor's context, including the run's correlation id and the injected clock.
    #[must_use]
    pub fn ctx(&self) -> &Ctx {
        &self.ctx
    }

    /// Fires when the job is cancelled, times out, loses its lease or shuts down.
    #[must_use]
    pub fn cancelled(&self) -> &CancellationToken {
        &self.cancelled
    }

    /// The run's optional absolute wall-clock deadline.
    #[must_use]
    pub fn deadline(&self) -> Option<Timestamp> {
        self.info.deadline
    }

    /// A stable external-side-effect key: `run_id:step:seq`, shared by every retry.
    #[must_use]
    pub fn idempotency_key(&self) -> &str {
        &self.idempotency_key
    }

    /// The durable data read at the start of this step.
    #[must_use]
    pub fn data(&self) -> &D {
        &self.data
    }

    /// The data the engine records with the step's successful transition.
    #[must_use]
    pub fn data_mut(&mut self) -> &mut D {
        &mut self.data
    }

    /// The signal consumed for this sequence, or `None` on other paths including timeout.
    #[must_use]
    pub fn signal(&self) -> Option<&Signal> {
        self.signal.as_ref()
    }

    /// Begins the workflow module's transaction on first use and returns the same transaction
    /// thereafter. The engine commits it with the step record; errors drop it and roll back.
    ///
    /// # Errors
    /// A retryable error when the module-role transaction cannot be opened.
    pub async fn tx(&mut self) -> Result<&mut Tx, StepError> {
        if self.transaction.is_none() {
            self.transaction = Some(
                Tx::begin(&self.db, self.schema.clone(), &self.ctx)
                    .await
                    .map_err(|_| {
                        StepError::retryable("could not begin workflow step transaction")
                    })?,
            );
        }
        self.transaction
            .as_mut()
            .ok_or_else(|| StepError::retryable("could not begin workflow step transaction"))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};
    use wrapt_core::time::Clock;
    use wrapt_fixture_widgets::SCHEMA as WIDGETS;
    use wrapt_testkit::{TestDb, manual_clock, user_ctx};

    use super::*;

    fn context(test: &TestDb) -> StepCx<Value> {
        let clock = manual_clock();
        let deadline = clock.now();
        StepCx::new(
            test.db().clone(),
            WIDGETS,
            user_ctx(clock),
            StepInfo {
                run_id: RunId::new(),
                kind: "widgets.workflow".into(),
                version: 3,
                subject_ref: "W-1".into(),
                step: "prepare".into(),
                seq: 2,
                attempt: 4,
                deadline: Some(deadline),
            },
            json!({"revision": 1}),
            Some(Signal {
                name: "review.decided".into(),
                payload: json!({"approved": true}),
                received_at: deadline,
            }),
            CancellationToken::new(),
        )
    }

    #[tokio::test]
    async fn step_context_exposes_run_data_signal_and_cancellation() {
        let test = TestDb::new().await.unwrap();
        let mut cx = context(&test);
        assert_eq!(cx.run_id(), cx.info.run_id);
        assert_eq!(cx.kind(), "widgets.workflow");
        assert_eq!(cx.version(), 3);
        assert_eq!(cx.subject_ref(), "W-1");
        assert_eq!(cx.step(), "prepare");
        assert_eq!((cx.seq(), cx.attempt()), (2, 4));
        assert_eq!(cx.deadline(), Some(cx.ctx().now()));
        assert_eq!(cx.idempotency_key(), format!("{}:prepare:2", cx.run_id()));
        assert_eq!(cx.data(), &json!({"revision": 1}));
        cx.data_mut()["revision"] = json!(2);
        assert_eq!(cx.data()["revision"], 2);
        let signal = cx.signal().unwrap();
        assert_eq!(signal.name, "review.decided");
        assert_eq!(signal.received_at, cx.ctx().now());
        assert_eq!(
            signal.payload_as::<Value>().unwrap(),
            json!({"approved": true})
        );
        assert!(!cx.cancelled().is_cancelled());
        cx.cancelled().cancel();
        assert!(cx.cancelled().is_cancelled());
        assert!(cx.transaction.is_none());
    }

    #[tokio::test]
    async fn step_transaction_is_lazy_reused_and_runs_as_the_module_with_the_steps_context() {
        let test = TestDb::new().await.unwrap();
        let mut cx = context(&test);
        let actor = cx.ctx().actor().clone();
        let correlation = cx.ctx().correlation_id();
        let now = cx.ctx().now();
        assert!(cx.transaction.is_none());
        let first = cx.tx().await.unwrap();
        assert_eq!(first.schema(), &WIDGETS);
        assert_eq!(first.actor(), Some(&actor));
        assert_eq!(first.correlation_id(), Some(correlation));
        let role: String = sqlx::query_scalar("SELECT current_user::text")
            .fetch_one(&mut **first)
            .await
            .unwrap();
        assert_eq!(role, WIDGETS.role());
        let first_id: i64 = sqlx::query_scalar("SELECT txid_current()::bigint")
            .fetch_one(&mut **first)
            .await
            .unwrap();
        let widget = wrapt_fixture_widgets::insert(first, "Step transaction", None, now)
            .await
            .unwrap();
        let second = cx.tx().await.unwrap();
        let second_id: i64 = sqlx::query_scalar("SELECT txid_current()::bigint")
            .fetch_one(&mut **second)
            .await
            .unwrap();
        assert_eq!(first_id, second_id);
        wrapt_fixture_widgets::get(second, widget).await.unwrap();
        cx.transaction.take().unwrap().rollback().await.unwrap();
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM fx_widgets.widget")
            .fetch_one(test.admin())
            .await
            .unwrap();
        assert_eq!(count, 0);
    }

    #[tokio::test]
    async fn step_transaction_errors_do_not_expose_database_content() {
        let test = TestDb::new().await.unwrap();
        let mut cx = context(&test);
        cx.schema = Schema::new("missing_workflow_schema");
        let error = cx.tx().await.unwrap_err();
        assert_eq!(
            error,
            StepError::retryable("could not begin workflow step transaction")
        );
    }
}
