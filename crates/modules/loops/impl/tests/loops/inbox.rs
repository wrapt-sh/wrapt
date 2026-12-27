//! The Inbox vocabulary, the describers and the auto-pause rule (AG7 D5, FR-62).

use std::sync::Arc;

use serde_json::{Value, json};
use sqlx::Row;
use wrapt_core::Actor;
use wrapt_core::principal::SYSTEM_USER_ID;
use wrapt_loops_api::{ErrorClass, LoopDefinition, RunLoop, RunMode, RunVersion};
use wrapt_shell_api::{
    Channel, EventView, InboxClass, InboxDescriber, InboxDraft, Lifecycle, Severity,
};

use super::support::fixture_body::Act;
use super::support::runs::{digest, published, run_and_drain, run_test, status};
use super::support::{Fx, digest_def, member, user};

fn describer(event_type: &str) -> Arc<dyn InboxDescriber> {
    wrapt_loops::inbox_describers()
        .into_iter()
        .find(|(t, _)| *t == event_type)
        .unwrap_or_else(|| panic!("no describer for {event_type}"))
        .1
}

fn system() -> Actor {
    Actor::System {
        user_id: SYSTEM_USER_ID,
        component: "loops".to_owned(),
    }
}

fn view(event_type: &str, subject: &str, payload: Value) -> EventView {
    EventView {
        event_type: event_type.to_owned(),
        schema_version: 1,
        occurred_at: "2026-10-25T12:00:00Z".parse().unwrap(),
        actor: system(),
        subject_ref: subject.parse().unwrap(),
        subject_id: uuid::Uuid::now_v7(),
        subject_version: None,
        payload,
        facets: None,
    }
}

fn run_payload(mode: &str, status: &str) -> Value {
    json!({
        "run_ref": "L-1/run-3", "loop_key": "L-1", "run_number": 3, "mode": mode,
        "status": status, "trigger_kind": "cron", "error_class": "executor_error",
        "owner_id": user(1).to_string(), "alert_recipients": [user(2).to_string(), user(1).to_string()]
    })
}

fn paused_payload(cause: &str) -> Value {
    json!({
        "cause": cause, "reason": "Fictional reason", "cancel_running": false,
        "owner_id": user(1).to_string(), "alert_recipients": [user(2).to_string()]
    })
}

fn recipients(draft: &InboxDraft) -> Vec<String> {
    draft.recipients.iter().map(ToString::to_string).collect()
}

#[test]
fn the_three_types_are_alerts_on_three_channels_and_the_pauses_resolve_on_resume() {
    let types = wrapt_loops::inbox_types();
    let by = |id: &str| types.iter().find(|t| t.id == id).unwrap();
    assert_eq!(types.len(), 3);
    for t in &types {
        assert_eq!(t.class, InboxClass::Alert);
        assert_eq!(t.lifecycle, Lifecycle::Event);
        assert_eq!(
            t.default_channels,
            &[
                Channel::InApp,
                Channel::EmailImmediate,
                Channel::EmailDigest
            ]
        );
    }
    assert_eq!(by("loops.run_failed").severity, Severity::Warn);
    assert!(by("loops.run_failed").resolve_on.is_empty());
    for id in ["loops.auto_paused", "loops.permission_revoked"] {
        assert_eq!(by(id).severity, Severity::Bad);
        assert_eq!(by(id).resolve_on, &["loops.loop.resumed"]);
    }
}

#[test]
fn a_failed_or_timed_out_normal_run_raises_one_item_for_the_owner_and_the_alert_recipients() {
    for status in ["failed", "timed_out"] {
        let event = view(
            "loops.run.failed",
            "L-1/run-3",
            run_payload("normal", status),
        );
        let drafts = describer("loops.run.failed").describe(&event);
        assert_eq!(drafts.len(), 1, "{status}");
        let d = &drafts[0];
        assert_eq!(d.type_id, "loops.run_failed");
        assert_eq!(
            recipients(d),
            [user(1).to_string(), user(2).to_string()],
            "the owner first, each once"
        );
        assert_eq!(d.subject_ref.as_ref().unwrap().to_string(), "L-1/run-3");
        assert_eq!(d.source_ref.as_deref(), Some("L-1/run-3"));
        // Keys only: no loop name, no instructions, no error text.
        assert!(
            d.title.contains("[[L-1/run-3]]") && d.title.contains("[[L-1]]"),
            "{}",
            d.title
        );
        assert!(d.title.contains("executor_error"));
        assert_eq!(d.body_md, "");
        assert_eq!(d.dedupe_key.as_deref(), Some("loops.run_failed:L-1/run-3"));
        assert!(!d.test);
    }
}

#[test]
fn a_test_run_and_other_endings_raise_nothing() {
    let d = describer("loops.run.failed");
    assert!(
        d.describe(&view(
            "loops.run.failed",
            "L-1/run-3",
            run_payload("test", "failed")
        ))
        .is_empty()
    );
    assert!(
        d.describe(&view(
            "loops.run.failed",
            "L-1/run-3",
            run_payload("normal", "cancelled")
        ))
        .is_empty()
    );
    assert!(
        d.describe(&view(
            "loops.run.failed",
            "L-1/run-3",
            json!({"nonsense": 1})
        ))
        .is_empty()
    );
    // An event from before the recipients were carried names nobody.
    let mut old = run_payload("normal", "failed");
    old.as_object_mut().unwrap().remove("owner_id");
    old.as_object_mut().unwrap().remove("alert_recipients");
    assert!(
        d.describe(&view("loops.run.failed", "L-1/run-3", old))
            .is_empty()
    );
}

#[test]
fn pauses_by_the_engine_raise_their_item_and_a_persons_pause_none() {
    let d = describer("loops.loop.paused");
    let auto = d.describe(&view(
        "loops.loop.paused",
        "L-1",
        paused_payload("auto_failures"),
    ));
    assert_eq!(auto.len(), 1);
    assert_eq!(auto[0].type_id, "loops.auto_paused");
    assert_eq!(
        recipients(&auto[0]),
        [user(1).to_string(), user(2).to_string()]
    );
    assert_eq!(auto[0].subject_ref.as_ref().unwrap().to_string(), "L-1");
    assert!(auto[0].title.contains("[[L-1]]"));
    assert!(
        !auto[0].title.contains("Fictional reason"),
        "the reason is not quoted"
    );
    assert!(
        auto[0]
            .dedupe_key
            .as_deref()
            .unwrap()
            .starts_with("loops.auto_paused:L-1:")
    );

    let revoked = d.describe(&view(
        "loops.loop.paused",
        "L-1",
        paused_payload("permission_revoked"),
    ));
    assert_eq!(revoked.len(), 1);
    assert_eq!(revoked[0].type_id, "loops.permission_revoked");

    for cause in ["manual", "frozen"] {
        assert!(
            d.describe(&view("loops.loop.paused", "L-1", paused_payload(cause)))
                .is_empty()
        );
    }
}

#[test]
fn the_owner_facet_stands_in_when_the_payload_lacks_the_owner() {
    let mut event = view(
        "loops.loop.paused",
        "L-1",
        json!({"cause": "auto_failures"}),
    );
    event.facets = json!({"owner": user(4).to_string()}).as_object().cloned();
    let drafts = describer("loops.loop.paused").describe(&event);
    assert_eq!(recipients(&drafts[0]), [user(4).to_string()]);
}

/// The view of the newest outbox event of `event_type`, as the Inbox would see it.
async fn latest(f: &Fx, event_type: &str) -> EventView {
    let row = f.events_of(event_type).await.pop().expect("an event");
    EventView {
        event_type: event_type.to_owned(),
        schema_version: row.get::<i16, _>("schema_version"),
        occurred_at: row.get("occurred_at"),
        actor: serde_json::from_value(row.get::<Value, _>("actor")).unwrap(),
        subject_ref: row.get::<String, _>("subject_ref").parse().unwrap(),
        subject_id: row.get("subject_id"),
        subject_version: None,
        payload: row.get("payload"),
        facets: row
            .get::<Option<Value>, _>("facets")
            .and_then(|v| v.as_object().cloned()),
    }
}

fn with_alerts() -> LoopDefinition {
    LoopDefinition {
        alert_recipients: vec![user(2)],
        ..digest_def()
    }
}

#[tokio::test]
async fn real_failure_events_carry_the_recipients_and_describe_to_items() {
    let f = Fx::new().await;
    let key = published(&f, with_alerts()).await;
    f.script.always(Act::Fail(ErrorClass::Timeout));
    let n = run_and_drain(&f, &key).await;
    assert_eq!(status(&f, &key, n).await, "timed_out");
    let event = latest(&f, "loops.run.failed").await;
    assert_eq!(event.payload["owner_id"], user(1).to_string());
    assert_eq!(
        event.payload["alert_recipients"],
        json!([user(2).to_string()])
    );
    let drafts = describer("loops.run.failed").describe(&event);
    assert_eq!(drafts.len(), 1);
    assert_eq!(
        recipients(&drafts[0]),
        [user(1).to_string(), user(2).to_string()]
    );
    assert!(drafts[0].title.contains("timed out"));
}

#[tokio::test]
async fn a_test_run_that_fails_has_an_event_and_no_item() {
    let f = Fx::new().await;
    let key = digest(&f).await;
    f.script.always(Act::Fail(ErrorClass::ExecutorError));
    run_test(&f, &key).await;
    f.drain().await;
    let event = latest(&f, "loops.run.failed").await;
    assert_eq!(event.payload["mode"], "test");
    assert!(describer("loops.run.failed").describe(&event).is_empty());
}

#[tokio::test]
async fn the_third_consecutive_failed_normal_run_pauses_the_loop_and_raises_the_item() {
    let f = Fx::new().await;
    let key = published(&f, with_alerts()).await;
    f.script.always(Act::Fail(ErrorClass::ExecutorError));
    for expected in [1, 2] {
        run_and_drain(&f, &key).await;
        assert_eq!(f.loop_col(&key, "consecutive_failures").await, expected);
        assert_eq!(f.loop_col(&key, "status").await, "active");
    }
    // A test run does not count, whether it fails or not.
    run_test(&f, &key).await;
    f.drain().await;
    assert_eq!(f.loop_col(&key, "consecutive_failures").await, 2);
    assert_eq!(f.loop_col(&key, "status").await, "active");

    let n = run_and_drain(&f, &key).await;
    assert_eq!(status(&f, &key, n).await, "failed");
    assert_eq!(f.loop_col(&key, "status").await, "paused");
    assert_eq!(f.loop_col(&key, "paused_cause").await, "auto_failures");
    assert_eq!(
        f.loop_col(&key, "paused_reason").await,
        "Paused after 3 failed runs"
    );

    let paused = latest(&f, "loops.loop.paused").await;
    assert_eq!(paused.payload["cause"], "auto_failures");
    assert_eq!(paused.payload["owner_id"], user(1).to_string());
    let drafts = describer("loops.loop.paused").describe(&paused);
    assert_eq!(drafts.len(), 1);
    assert_eq!(drafts[0].type_id, "loops.auto_paused");
    assert_eq!(
        recipients(&drafts[0]),
        [user(1).to_string(), user(2).to_string()]
    );
    // The pause went through the service's internals: the schedule is gone after the sync.
    assert!(f.schedules(&key).await.is_empty());
    // The third run's own failure item is raised as well.
    let failed = latest(&f, "loops.run.failed").await;
    assert_eq!(describer("loops.run.failed").describe(&failed).len(), 1);

    // Resuming resets the count; the pause item resolves on `loops.loop.resumed`.
    f.service
        .resume(&f.cx(member(1)), &key, None)
        .await
        .unwrap();
    assert_eq!(f.loop_col(&key, "consecutive_failures").await, 0);
    assert_eq!(f.events_of("loops.loop.resumed").await.len(), 1);
}

#[tokio::test]
async fn a_success_resets_the_count() {
    let f = Fx::new().await;
    let key = digest(&f).await;
    f.script.then([
        Act::Fail(ErrorClass::ExecutorError),
        Act::Fail(ErrorClass::ExecutorError),
        Act::Succeed,
        Act::Fail(ErrorClass::ExecutorError),
        Act::Fail(ErrorClass::ExecutorError),
    ]);
    for _ in 0..5 {
        run_and_drain(&f, &key).await;
    }
    assert_eq!(f.loop_col(&key, "status").await, "active");
    assert_eq!(f.loop_col(&key, "consecutive_failures").await, 2);
    f.script.always(Act::Fail(ErrorClass::ExecutorError));
    run_and_drain(&f, &key).await;
    assert_eq!(f.loop_col(&key, "status").await, "paused");
    assert_eq!(f.loop_col(&key, "paused_cause").await, "auto_failures");
}

#[tokio::test]
async fn a_permission_revoked_pause_raises_its_item() {
    let f = Fx::new().await;
    let key = published(&f, with_alerts()).await;
    f.script.then([Act::Fail(ErrorClass::PermissionRevoked)]);
    let n = run_and_drain(&f, &key).await;
    assert_eq!(status(&f, &key, n).await, "failed");
    assert_eq!(f.loop_col(&key, "paused_cause").await, "permission_revoked");
    let paused = latest(&f, "loops.loop.paused").await;
    let drafts = describer("loops.loop.paused").describe(&paused);
    assert_eq!(drafts.len(), 1);
    assert_eq!(drafts[0].type_id, "loops.permission_revoked");
    assert_eq!(
        recipients(&drafts[0]),
        [user(1).to_string(), user(2).to_string()]
    );
    // It is one failure, not three: the auto-pause rule did not also fire.
    assert_eq!(f.events_of("loops.loop.paused").await.len(), 1);
    let _ = (RunLoop {
        mode: RunMode::Normal,
        version: RunVersion::Current,
    },);
}
