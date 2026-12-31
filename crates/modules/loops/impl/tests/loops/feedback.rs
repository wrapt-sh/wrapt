//! `loops.feedback`: what happened to a run's outputs after the run (AG7 D6, FR-34).

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::refs::Ref;
use wrapt_db::{Schema, Tx};
use wrapt_events::{
    AclSnapshot, Emitter, EventDraft, EventFilter, EventSpec, Events, ModuleEvents, Subject,
};
use wrapt_loops::SCHEMA;
use wrapt_shell_api::events::ProposalEventV1;
use wrapt_tasks_api::{SuggestionAcceptedV1, SuggestionDismissedV1};

use super::support::fixture_body::{Act, Op};
use super::support::runs::{digest, outputs, run_and_drain, status};
use super::support::{Fx, member, user};

const PROPOSAL_TYPES: [&str; 8] = [
    "review.proposal.approved",
    "review.proposal.applied",
    "review.proposal.auto_applied",
    "review.proposal.rejected",
    "review.proposal.expired",
    "review.proposal.withdrawn",
    "review.proposal.failed",
    "review.proposal.reverted",
];

/// An event registry that knows the shell's and Tasks' events as platform events (so a test can
/// emit them) and runs the feedback consumer.
fn registry() -> Events {
    let mut spec = wrapt_loops::feedback_consumer();
    spec.backoff = wrapt_events::Backoff {
        initial: std::time::Duration::from_millis(1),
        max: std::time::Duration::from_millis(1),
    };
    let proposal_events = PROPOSAL_TYPES
        .iter()
        .map(|t| EventSpec::new(*t).version::<ProposalEventV1>(1))
        .collect();
    Events::builder()
        .module(wrapt_graph::events::module_events())
        .module(wrapt_loops::module_events())
        .module(ModuleEvents {
            schema: Schema::new("review"),
            module: "review",
            emitter: Emitter::Platform,
            events: proposal_events,
            describer: None,
        })
        .module(ModuleEvents {
            schema: Schema::new("tasks"),
            module: "tasks",
            emitter: Emitter::Platform,
            events: vec![
                EventSpec::new("tasks.task.suggestion_accepted").version::<SuggestionAcceptedV1>(1),
                EventSpec::new("tasks.task.suggestion_dismissed")
                    .version::<SuggestionDismissedV1>(1),
            ],
            describer: None,
        })
        .consumer(spec)
        .build()
        .unwrap()
}

#[test]
fn the_consumer_listens_to_the_review_and_suggestion_events() {
    let spec = wrapt_loops::feedback_consumer();
    assert_eq!(spec.name, "loops.feedback");
    let EventFilter::Types(types) = spec.filter else {
        panic!("a type filter");
    };
    for t in PROPOSAL_TYPES {
        assert!(types.contains(&t), "{t}");
    }
    assert!(types.contains(&"tasks.task.suggestion_accepted"));
    assert!(types.contains(&"tasks.task.suggestion_dismissed"));
    assert_eq!(types.len(), 10);
}

fn proposal(key: &str, state: &str, source_ref: &str, reason: Option<&str>) -> Value {
    let mut p = json!({
        "id": Uuid::now_v7(), "key": key, "kind": "notes.edit", "class": "entity_patch",
        "state": state, "source_ref": source_ref, "source_id": null,
        "created_by": user(1).to_string(), "reviewers": [], "decided_by": "user"
    });
    if let Some(reason) = reason {
        p["reason_code"] = json!(reason);
    }
    p
}

async fn emit(f: &Fx, events: &Events, by: u128, event_type: &str, subject: &str, payload: Value) {
    let cx = f.cx(member(by));
    let mut tx = Tx::begin(f.test.db(), SCHEMA, &cx).await.unwrap();
    let reference: Ref = subject.parse().unwrap();
    let draft = EventDraft::new(
        event_type,
        Subject {
            reference,
            id: Uuid::now_v7(),
            version: None,
        },
        &payload,
        AclSnapshot::org(),
    )
    .unwrap();
    events.emit_platform(&mut tx, draft).await.unwrap();
    tx.commit().await.unwrap();
}

async fn by_ref(f: &Fx, key: &str, n: i64, reference: &str) -> super::support::runs::Out {
    outputs(f, key, n)
        .await
        .into_iter()
        .find(|o| {
            o.proposal_ref.as_deref() == Some(reference)
                || o.target_ref.as_deref() == Some(reference)
        })
        .unwrap_or_else(|| panic!("no output for {reference}"))
}

#[tokio::test]
async fn proposal_and_suggestion_events_update_the_outputs_and_a_replay_changes_nothing() {
    let f = Fx::new().await;
    let events = registry();
    let key = digest(&f).await;
    let mut ops: Vec<Op> = (1..=7).map(|i| Op::propose(&format!("f{i}"))).collect();
    ops.push(Op::task("a"));
    ops.push(Op::task("b"));
    f.script.then([Act::Writes(ops)]);
    let n = run_and_drain(&f, &key).await;
    assert_eq!(status(&f, &key, n).await, "needs_review");
    let source = format!("{key}/run-{n}");

    emit(
        &f,
        &events,
        2,
        "review.proposal.approved",
        "PC-1",
        proposal("PC-1", "approved", &source, None),
    )
    .await;
    emit(
        &f,
        &events,
        3,
        "review.proposal.rejected",
        "PC-2",
        proposal("PC-2", "rejected", &source, Some("wrong")),
    )
    .await;
    emit(
        &f,
        &events,
        9,
        "review.proposal.expired",
        "PC-3",
        proposal("PC-3", "expired", &source, None),
    )
    .await;
    emit(
        &f,
        &events,
        9,
        "review.proposal.withdrawn",
        "PC-4",
        proposal("PC-4", "withdrawn", &source, None),
    )
    .await;
    emit(
        &f,
        &events,
        9,
        "review.proposal.failed",
        "PC-5",
        proposal("PC-5", "failed", &source, None),
    )
    .await;
    emit(
        &f,
        &events,
        2,
        "review.proposal.applied",
        "PC-6",
        proposal("PC-6", "applied", &source, None),
    )
    .await;
    emit(
        &f,
        &events,
        2,
        "review.proposal.reverted",
        "PC-6",
        proposal("PC-6", "reverted", &source, None),
    )
    .await;
    emit(
        &f,
        &events,
        9,
        "review.proposal.auto_applied",
        "PC-7",
        proposal("PC-7", "auto_applied", &source, None),
    )
    .await;
    // Not a loop's proposal, and a run that does not exist: both are ignored without an error.
    emit(
        &f,
        &events,
        2,
        "review.proposal.approved",
        "PC-50",
        proposal("PC-50", "approved", "TH-1", None),
    )
    .await;
    emit(
        &f,
        &events,
        2,
        "review.proposal.approved",
        "PC-51",
        proposal("PC-51", "approved", &format!("{key}/run-99"), None),
    )
    .await;
    emit(
        &f,
        &events,
        2,
        "tasks.task.suggestion_accepted",
        "T-100",
        json!({"status": "todo", "assignee_id": null}),
    )
    .await;
    emit(
        &f,
        &events,
        3,
        "tasks.task.suggestion_dismissed",
        "T-101",
        json!({"reason": "dismissed"}),
    )
    .await;
    // A task that no loop suggested.
    emit(
        &f,
        &events,
        3,
        "tasks.task.suggestion_dismissed",
        "T-999",
        json!({"reason": "dismissed"}),
    )
    .await;

    let report = wrapt_testkit::events::drain(&events, f.test.db())
        .await
        .unwrap();
    assert_eq!(report.parked["loops.feedback"], 0, "{report:?}");

    let got = |o: &super::support::runs::Out| (o.state.clone(), o.reason.clone(), o.resolved_by);
    let a = by_ref(&f, &key, n, "PC-1").await;
    assert_eq!(got(&a), ("accepted".into(), None, Some(user(2).as_uuid())));
    let r = by_ref(&f, &key, n, "PC-2").await;
    assert_eq!(
        got(&r),
        (
            "rejected".into(),
            Some("wrong".into()),
            Some(user(3).as_uuid())
        )
    );
    assert_eq!(by_ref(&f, &key, n, "PC-3").await.state, "expired");
    assert_eq!(by_ref(&f, &key, n, "PC-4").await.state, "withdrawn");
    let failed = by_ref(&f, &key, n, "PC-5").await;
    assert_eq!(failed.state, "failed");
    assert_eq!(failed.reason.as_deref(), Some("the application failed"));
    let undone = by_ref(&f, &key, n, "PC-6").await;
    assert_eq!(
        (undone.state.as_str(), undone.reason.as_deref()),
        ("rejected", Some("reverted"))
    );
    assert_eq!(by_ref(&f, &key, n, "PC-7").await.state, "applied");
    let t = by_ref(&f, &key, n, "T-100").await;
    assert_eq!(got(&t), ("accepted".into(), None, Some(user(2).as_uuid())));
    let d = by_ref(&f, &key, n, "T-101").await;
    assert_eq!(
        got(&d),
        (
            "rejected".into(),
            Some("dismissed".into()),
            Some(user(3).as_uuid())
        )
    );

    let before = outputs(&f, &key, n).await;
    let processed = |f: &Fx| {
        let db = f.test.admin().clone();
        async move {
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM loops.processed_event WHERE consumer = 'loops.feedback'",
            )
            .fetch_one(&db)
            .await
            .unwrap()
        }
    };
    assert_eq!(processed(&f).await, 13);
    // Replay the whole log: each event is deduplicated, no state moves.
    wrapt_testkit::events::replay(&events, f.test.db(), "loops.feedback")
        .await
        .unwrap();
    assert_eq!(outputs(&f, &key, n).await, before);
    assert_eq!(processed(&f).await, 13);
}

#[tokio::test]
async fn an_event_for_a_run_that_has_not_recorded_its_output_yet_is_retried_until_it_has() {
    let f = Fx::new().await;
    let events = registry();
    let key = digest(&f).await;
    // The run is open (sleeping) and has not written the proposal yet.
    f.script
        .then([Act::Sleep(std::time::Duration::from_secs(300))]);
    let run = super::support::runs::run_now(&f, &key).await;
    f.drain_now().await;
    assert_eq!(status(&f, &key, run.number).await, "running");
    let source = format!("{key}/run-{}", run.number);
    emit(
        &f,
        &events,
        2,
        "review.proposal.approved",
        "PC-1",
        proposal("PC-1", "approved", &source, None),
    )
    .await;
    let report = wrapt_testkit::events::drain(&events, f.test.db())
        .await
        .unwrap();
    // Five attempts failed and rolled back: the event is parked, nothing is marked processed.
    assert_eq!(report.parked["loops.feedback"], 1);
    let processed: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM loops.processed_event WHERE consumer = 'loops.feedback'",
    )
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(processed, 0);
}

#[tokio::test]
async fn a_failed_application_that_is_retried_and_then_reverted_moves_the_output_each_time() {
    let f = Fx::new().await;
    let events = registry();
    let key = digest(&f).await;
    f.script.then([Act::Writes(vec![Op::propose("r1")])]);
    let n = run_and_drain(&f, &key).await;
    let source = format!("{key}/run-{n}");
    let step = |event: &'static str| {
        let (f, events, source, key) = (&f, &events, source.clone(), key.clone());
        async move {
            emit(
                f,
                events,
                2,
                &format!("review.proposal.{event}"),
                "PC-1",
                proposal("PC-1", event, &source, None),
            )
            .await;
            let report = wrapt_testkit::events::drain(events, f.test.db())
                .await
                .unwrap();
            assert_eq!(report.parked["loops.feedback"], 0, "{report:?}");
            by_ref(f, &key, n, "PC-1").await
        }
    };
    let failed = step("failed").await;
    assert_eq!(failed.state, "failed");
    assert_eq!(failed.reason.as_deref(), Some("the application failed"));
    // The owner fixes the cause and retries: the proposal is applied.
    let retried = step("applied").await;
    assert_eq!(retried.state, "accepted");
    assert_eq!(
        retried.reason, None,
        "the obsolete failure reason is cleared"
    );
    let reverted = step("reverted").await;
    assert_eq!(
        (reverted.state.as_str(), reverted.reason.as_deref()),
        ("rejected", Some("reverted"))
    );
}
