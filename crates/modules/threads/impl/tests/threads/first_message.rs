//! The first message is the first turn (threads-composer E3, TC3): `CreateThread.message` is
//! stored as one chat message by the owner, sent once through admission, never again after the
//! agent took it; the session-start marker and the pending first input are thread columns.

use super::support::*;
use serde_json::json;
use wrapt_threads::sandbox;
use wrapt_threads_api::internal::{DriverCommandBody, DriverCommandsQuery, StepItem, StepReport};
use wrapt_threads_api::{StepState, ThreadsError};

use super::stream::{batch, ev};

async fn sends(fx: &Fx, generation: u64) -> Vec<(String, Vec<String>, bool)> {
    sandbox::driver_commands(
        &fx.deps,
        "th-1",
        &DriverCommandsQuery {
            generation,
            after: 0,
            wait: None,
        },
    )
    .await
    .unwrap()
    .commands
    .into_iter()
    .filter_map(|c| match c.body {
        DriverCommandBody::Send {
            text,
            refs,
            interrupt,
            ..
        } => Some((text, refs, interrupt)),
        _ => None,
    })
    .collect()
}

async fn create(fx: &Fx, message: &str) -> Result<wrapt_threads_api::Thread, ThreadsError> {
    fx.service
        .create(&fx.cx(member(1)), input(json!({ "message": message })))
        .await
}

fn pointers(e: &ThreadsError) -> Vec<String> {
    match e {
        ThreadsError::Invalid(errors) => errors.iter().map(|f| f.pointer.clone()).collect(),
        other => panic!("expected Invalid, got {other:?}"),
    }
}

async fn start_agent(fx: &Fx) {
    sandbox::report_steps(
        &fx.deps,
        "th-1",
        &StepReport {
            epoch: None,
            generation: 1,
            steps: vec![StepItem {
                key: "start_agent".to_owned(),
                state: StepState::Done,
                started_at: Some(fx.now()),
                finished_at: Some(fx.now()),
                detail: None,
            }],
        },
    )
    .await
    .unwrap();
}

const MESSAGE: &str = "Fix the login redirect.\nSee [[T-205]] and [[M-3]] and [[T-205]].";

#[tokio::test]
async fn a_message_titles_the_thread_from_its_first_line() {
    let fx = Fx::new().await;
    let t = create(&fx, &format!("  {MESSAGE}  ")).await.unwrap();
    assert_eq!(t.summary.title, "Fix the login redirect.");
    let (goal, untitled): (String, bool) =
        sqlx::query_as("SELECT goal, untitled FROM threads.thread WHERE number = 1")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(goal, MESSAGE);
    assert!(!untitled);
}

#[tokio::test]
async fn a_message_is_stored_as_one_user_message_by_the_owner_with_its_refs() {
    let fx = Fx::new().await;
    create(&fx, MESSAGE).await.unwrap();
    let rows: Vec<(String, String, serde_json::Value)> = sqlx::query_as(
        "SELECT kind, origin, payload FROM threads.event
         WHERE thread_id = (SELECT id FROM threads.thread WHERE number = 1)",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    let users: Vec<_> = rows.iter().filter(|r| r.0 == "message.user").collect();
    assert_eq!(users.len(), 1, "{rows:?}");
    assert_eq!(users[0].1, "chat");
    assert_eq!(users[0].2["text"], MESSAGE);
    assert_eq!(users[0].2["by"], user(1).to_string());
    assert_eq!(users[0].2["refs"], json!(["T-205", "M-3"]));
    let seq: Option<i64> =
        sqlx::query_scalar("SELECT first_input_seq FROM threads.thread WHERE number = 1")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert!(seq.is_some());
}

#[tokio::test]
async fn the_message_posted_event_follows_the_created_event_once() {
    let fx = Fx::new().await;
    create(&fx, MESSAGE).await.unwrap();
    let types: Vec<String> = sqlx::query_scalar(
        "SELECT type FROM events.outbox
         WHERE type IN ('threads.thread.created', 'threads.message.posted')
         ORDER BY occurred_at, id",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(types, ["threads.thread.created", "threads.message.posted"]);
}

#[tokio::test]
async fn the_message_is_delivered_once_as_the_first_input_after_admission() {
    let fx = Fx::new().await;
    create(&fx, MESSAGE).await.unwrap();
    assert_eq!(
        sends(&fx, 1).await,
        [(
            MESSAGE.to_owned(),
            vec!["T-205".to_owned(), "M-3".to_owned()],
            false
        )]
    );
    // Polling again does not add another.
    assert_eq!(sends(&fx, 1).await.len(), 1);
}

#[tokio::test]
async fn on_a_queued_thread_nothing_is_sent_before_admission() {
    let fx = Fx::new().await;
    fx.leases.set_seat(false);
    let t = create(&fx, MESSAGE).await.unwrap();
    assert_eq!(t.summary.status, wrapt_threads_api::ThreadStatus::Queued);
    let commands: i64 = sqlx::query_scalar("SELECT count(*) FROM threads.driver_command")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(commands, 0);
    fx.leases.set_seat(true);
    assert_eq!(
        wrapt_threads::pool::jobs::dispatch(&fx.deps).await.unwrap(),
        1
    );
    assert_eq!(sends(&fx, 1).await.len(), 1);
    assert_eq!(sends(&fx, 1).await[0].0, MESSAGE);
}

#[tokio::test]
async fn the_message_is_not_delivered_again_once_the_agent_took_it() {
    let fx = Fx::new().await;
    let t = create(&fx, MESSAGE).await.unwrap();
    start_agent(&fx).await;
    sandbox::ingest(
        &fx.deps,
        "th-1",
        &batch(1, vec![ev("turn.started", json!({}))]),
    )
    .await
    .unwrap();
    let (started, pending): (bool, Option<i64>) = sqlx::query_as(
        "SELECT session_started, first_input_seq FROM threads.thread WHERE number = 1",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert!(started);
    assert_eq!(pending, None);
    // Re-provisioned: suspended and resumed into a new generation.
    let cx = fx.cx(member(1));
    fx.service.suspend(&cx, &t.summary.key, None).await.unwrap();
    fx.report_sandbox(&t.summary.key, "suspended_hot").await;
    let r = fx.service.resume(&cx, &t.summary.key, None).await.unwrap();
    assert_eq!(r.sandbox.unwrap().generation, 3);
    assert!(sends(&fx, 3).await.is_empty());
    assert!(sandbox::binding(&fx.deps, "th-1").await.unwrap().resume);
}

#[tokio::test]
async fn an_agent_message_also_counts_as_taking_the_message() {
    let fx = Fx::new().await;
    create(&fx, MESSAGE).await.unwrap();
    start_agent(&fx).await;
    sandbox::ingest(
        &fx.deps,
        "th-1",
        &batch(1, vec![ev("message.agent", json!({"text": "On it."}))]),
    )
    .await
    .unwrap();
    let started: bool =
        sqlx::query_scalar("SELECT session_started FROM threads.thread WHERE number = 1")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert!(started);
}

#[tokio::test]
async fn a_message_of_20000_characters_is_delivered_and_one_more_is_refused() {
    let fx = Fx::new().await;
    let long = "a".repeat(20_000);
    create(&fx, &long).await.unwrap();
    assert_eq!(sends(&fx, 1).await[0].0, long);
    let e = create(&fx, &"a".repeat(20_001)).await.unwrap_err();
    assert_eq!(pointers(&e), ["/message"]);
}

/// Revision 4: 20,000 four-byte characters are 80,000 bytes, over
/// `MAX_INLINE_BYTES`, so the message is stored as a `text_ref` blob; delivery resolves it.
#[tokio::test]
async fn a_message_of_80000_bytes_is_stored_as_a_blob_and_delivered_in_full_once() {
    let fx = Fx::new().await;
    let long = "\u{1F600}".repeat(20_000);
    assert_eq!(long.len(), 80_000);
    create(&fx, &long).await.unwrap();
    let payload: serde_json::Value = sqlx::query_scalar(
        "SELECT payload FROM threads.event
         WHERE kind = 'message.user'
           AND thread_id = (SELECT id FROM threads.thread WHERE number = 1)",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert!(payload.get("text").is_none(), "{payload}");
    assert!(
        payload["text_ref"]
            .as_str()
            .is_some_and(|r| r.starts_with("blob:")),
        "{payload}"
    );
    let first = sends(&fx, 1).await;
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].0, long);
    assert_eq!(sends(&fx, 1).await.len(), 1);
}

/// A first input with neither inline text nor a blob is logged as an error and sends nothing;
/// the thread is still admitted.
#[tokio::test]
async fn a_first_input_with_no_text_and_no_blob_sends_nothing_and_admission_goes_on() {
    let fx = Fx::new().await;
    fx.leases.set_seat(false);
    create(&fx, MESSAGE).await.unwrap();
    sqlx::query("UPDATE threads.event SET payload = payload - 'text' WHERE kind = 'message.user'")
        .execute(fx.test.admin())
        .await
        .unwrap();
    fx.leases.set_seat(true);
    assert_eq!(
        wrapt_threads::pool::jobs::dispatch(&fx.deps).await.unwrap(),
        1
    );
    assert!(sends(&fx, 1).await.is_empty());
}

/// Revision 4: one title rule. The message's first line names the thread even
/// when a task is linked.
#[tokio::test]
async fn a_message_titles_the_thread_from_its_first_line_even_with_a_task() {
    let fx = Fx::new().await;
    fx.entity("T", 1, "Fix login redirect", "org", &[], None)
        .await;
    let t = fx
        .service
        .create(
            &fx.cx(member(1)),
            input(json!({"message": "Check the cookie domain.\nThen redeploy.", "task": "T-1"})),
        )
        .await
        .unwrap();
    assert_eq!(t.summary.title, "Check the cookie domain.");
}

/// An explicit title wins over the message: the composer sends a task with no typed text as
/// "Work on [[T-1]]." with the task's title, so the thread is named after the task.
#[tokio::test]
async fn an_explicit_title_wins_over_the_message() {
    let fx = Fx::new().await;
    fx.entity("T", 1, "Fix login redirect", "org", &[], None)
        .await;
    let t = fx
        .service
        .create(
            &fx.cx(member(1)),
            input(json!({
                "message": "Work on [[T-1]].",
                "task": "T-1",
                "title": "Fix login redirect",
            })),
        )
        .await
        .unwrap();
    assert_eq!(t.summary.title, "Fix login redirect");
    assert_eq!(
        sends(&fx, 1).await,
        [("Work on [[T-1]].".to_owned(), vec!["T-1".to_owned()], false)]
    );
}

#[tokio::test]
async fn the_first_binding_does_not_resume_and_pins_the_harness() {
    let fx = Fx::new().await;
    fx.harness.install(super::support::harness::bundle(
        "acme-harness",
        "1.0.0",
        'a',
    ));
    create(&fx, MESSAGE).await.unwrap();
    let b = sandbox::binding(&fx.deps, "th-1").await.unwrap();
    assert!(!b.resume);
    assert_eq!(b.harnesses.len(), 1);
    let pins: Vec<(String, String)> = sqlx::query_as(
        "SELECT plugin_id, version FROM threads.thread_harness
         WHERE thread_id = (SELECT id FROM threads.thread WHERE number = 1)",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(pins, [("acme-harness".to_owned(), "1.0.0".to_owned())]);
}

#[tokio::test]
async fn a_message_with_a_goal_or_an_empty_message_is_refused() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let both = fx
        .service
        .create(&cx, input(json!({"message": "Hi", "goal": "Hi"})))
        .await
        .unwrap_err();
    assert_eq!(pointers(&both), ["/message"]);
    for empty in ["", "  \n "] {
        let e = create(&fx, empty).await.unwrap_err();
        assert_eq!(pointers(&e), ["/message"], "{empty:?}");
    }
    assert_eq!(fx.thread_count().await, 0);
}

#[tokio::test]
async fn more_than_20_refs_in_a_message_are_refused() {
    let fx = Fx::new().await;
    let many: String = (1..=21).map(|n| format!("[[T-{n}]] ")).collect();
    let e = create(&fx, &many).await.unwrap_err();
    assert_eq!(pointers(&e), ["/message"]);
    let ok: String = (1..=20).map(|n| format!("[[T-{n}]] ")).collect();
    create(&fx, &ok).await.unwrap();
}

#[tokio::test]
async fn brackets_that_are_not_entity_keys_are_plain_text() {
    let fx = Fx::new().await;
    // Pasted code: `[["c1"]]` is not an entity key, and 25 of them do not count toward the 20.
    let code: String = (1..=25).map(|n| format!("df[[\"c{n}\"]] ")).collect();
    let text = format!("Fix the frame.\n{code}\nSee [[T-205]].");
    create(&fx, &text).await.unwrap();
    let payload: serde_json::Value = sqlx::query_scalar(
        "SELECT payload FROM threads.event WHERE kind = 'message.user'
         AND thread_id = (SELECT id FROM threads.thread WHERE number = 1)",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(payload["text"], text);
    assert_eq!(payload["refs"], json!(["T-205"]));
}
