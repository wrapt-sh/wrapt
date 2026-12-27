//! SV9 T4.4: every step records the four workflow attributes inside the job attempt.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;
use support::log;
use support::workflows::*;
use wrapt_jobs::Workflow;

#[tokio::test]
async fn step_spans_record_kind_step_run_id_and_sequence_inside_job_run() {
    let env = setup::<Engine>(Arc::new(Script::default())).await;
    let run = start::<Engine>(&env, "chain").await;
    let logs = log::capture();
    drain(&env).await;
    let spans = logs.spans();
    let steps = spans
        .iter()
        .filter(|s| s.name == "workflow.step")
        .collect::<Vec<_>>();
    assert_eq!(steps.len(), 3, "{spans:?}");
    for (seq, step) in [(1, "prepare"), (2, "finish"), (3, "third")] {
        let span = steps
            .iter()
            .find(|s| s.fields.get("workflow.seq") == Some(&seq.to_string()))
            .unwrap();
        assert_eq!(
            span.fields["workflow.kind"],
            format!("{:?}", Flow::<Engine>::KIND)
        );
        assert_eq!(span.fields["workflow.step"], format!("{step:?}"));
        assert_eq!(span.fields["workflow.run_id"], run.to_string());
        assert_eq!(span.parent.as_deref(), Some("job.run"));
    }
}
