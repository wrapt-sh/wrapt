//! The context ring (program threads-composer, TC10): the `context.report` event the guest sends
//! in the ordinary batch is stored in `threads.thread`, served as `Thread.context_usage`, and
//! never written to the event log. It emits no `threads.thread.updated`.

use serde_json::{Value, json};
use wrapt_core::Timestamp;
use wrapt_threads::sandbox;
use wrapt_threads_api::ContextUsage;
use wrapt_threads_api::internal::{EventBatchAck, NewEvent};

use super::stream::{batch, ev, live};
use super::support::*;

const T0: i64 = 1_800_000_000;

/// A `context.report` at `T0 + at` seconds.
fn report(at: i64, data: Value) -> NewEvent {
    let mut e = ev("context.report", data);
    e.at = Timestamp::from_jiff(jiff::Timestamp::from_second(T0 + at).unwrap());
    e
}

async fn announce(fx: &Fx, capabilities: &[&str]) {
    sqlx::query("UPDATE threads.sandbox SET machine = $1")
        .bind(json!({"id": "m-fictional-1", "capabilities": capabilities}))
        .execute(fx.test.admin())
        .await
        .unwrap();
}

/// A live `TH-1` on a machine that announced `context_v1`, on Claude Opus (whose reports below
/// carry the window, 1,000,000, as Claude Code's do).
async fn ready(fx: &Fx) {
    live(fx).await;
    announce(fx, &["context_v1"]).await;
    set_model(fx, "claude-opus-5-5").await;
}

async fn set_model(fx: &Fx, model: &str) {
    sqlx::query("UPDATE threads.thread SET model = $1")
        .bind(model)
        .execute(fx.test.admin())
        .await
        .unwrap();
}

async fn send(fx: &Fx, generation: u64, events: Vec<NewEvent>) -> EventBatchAck {
    sandbox::ingest(&fx.deps, "th-1", &batch(generation, events))
        .await
        .unwrap()
}

async fn served(fx: &Fx) -> Option<ContextUsage> {
    fx.service
        .get(&fx.cx(member(1)), "TH-1")
        .await
        .unwrap()
        .context_usage
}

fn cu(used: u64, window: u64) -> Option<ContextUsage> {
    Some(ContextUsage { used, window })
}

async fn count(fx: &Fx, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

async fn stored(fx: &Fx) -> (Option<i64>, Option<i64>) {
    sqlx::query_as("SELECT context_tokens, context_window FROM threads.thread")
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

async fn usage_rows(fx: &Fx) -> Vec<(String, i64, i64, i64, i64)> {
    sqlx::query_as(
        "SELECT model, input, cache_read, cache_write, output FROM threads.thread_usage ORDER BY model",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn a_report_is_stored_served_and_never_written_to_the_event_log() {
    let fx = Fx::new().await;
    ready(&fx).await;
    assert_eq!(served(&fx).await, None);
    let seq = count(&fx, "SELECT last_seq FROM threads.thread").await;
    let events = count(&fx, "SELECT count(*) FROM threads.event").await;
    let ack = send(
        &fx,
        1,
        vec![report(0, json!({"used": 120_000, "window": 200_000}))],
    )
    .await;
    assert_eq!(ack.assigned.len(), 1);
    assert_eq!(ack.assigned[0].seq, None);
    assert_eq!(count(&fx, "SELECT last_seq FROM threads.thread").await, seq);
    assert_eq!(
        count(&fx, "SELECT count(*) FROM threads.event").await,
        events
    );
    assert_eq!(
        count(&fx, "SELECT count(*) FROM threads.event_receipt").await,
        0
    );
    assert_eq!(served(&fx).await, cu(120_000, 200_000));
    assert!(fx.sink.seqs().is_empty());
}

/// The window is the agent's own report: no agent lists one, so the catalogs have none to fall
/// back on (OS5b-1 D5); a report without one is stored and not served.
#[tokio::test]
async fn the_window_is_the_agents_own_report() {
    let fx = Fx::new().await;
    ready(&fx).await;
    send(&fx, 1, vec![report(0, json!({"used": 50_000}))]).await;
    assert_eq!(stored(&fx).await, (Some(50_000), None));
    assert_eq!(served(&fx).await, None);
    send(
        &fx,
        1,
        vec![report(10, json!({"used": 60_000, "window": 400_000}))],
    )
    .await;
    assert_eq!(served(&fx).await, cu(60_000, 400_000));
    // A window of 0 counts as absent.
    send(
        &fx,
        1,
        vec![report(20, json!({"used": 70_000, "window": 0}))],
    )
    .await;
    assert_eq!(stored(&fx).await, (Some(70_000), None));
    assert_eq!(served(&fx).await, None);
}

#[tokio::test]
async fn a_model_the_table_does_not_know_with_no_window_is_stored_but_not_served() {
    let fx = Fx::new().await;
    ready(&fx).await;
    set_model(&fx, "model-not-in-the-table").await;
    send(&fx, 1, vec![report(0, json!({"used": 5_000}))]).await;
    assert_eq!(stored(&fx).await, (Some(5_000), None));
    assert_eq!(served(&fx).await, None);
}

#[tokio::test]
async fn usage_accounting_is_unchanged_by_a_report() {
    let usage = || {
        ev(
            "usage",
            json!({"model": "claude-opus-5-5", "input": 10, "cache_read": 5, "cache_write": 2, "output": 7}),
        )
    };
    let fx = Fx::new().await;
    ready(&fx).await;
    send(&fx, 1, vec![usage(), usage()]).await;
    let without = usage_rows(&fx).await;
    assert!(!without.is_empty());

    let fx = Fx::new().await;
    ready(&fx).await;
    send(
        &fx,
        1,
        vec![
            usage(),
            report(0, json!({"used": 999, "window": 1000})),
            usage(),
        ],
    )
    .await;
    assert_eq!(usage_rows(&fx).await, without);
    assert_eq!(served(&fx).await, cu(999, 1000));
}

#[tokio::test]
async fn it_is_not_served_without_context_v1_but_is_stored() {
    let fx = Fx::new().await;
    ready(&fx).await;
    announce(&fx, &["git_status_v1"]).await;
    send(
        &fx,
        1,
        vec![report(0, json!({"used": 1_000, "window": 1_000_000}))],
    )
    .await;
    assert_eq!(stored(&fx).await, (Some(1_000), Some(1_000_000)));
    assert_eq!(served(&fx).await, None);
    announce(&fx, &["context_v1"]).await;
    assert_eq!(served(&fx).await, cu(1_000, 1_000_000));
}

#[tokio::test]
async fn the_last_report_of_a_batch_wins() {
    let fx = Fx::new().await;
    ready(&fx).await;
    send(
        &fx,
        1,
        vec![
            report(0, json!({"used": 1_000, "window": 1_000_000})),
            report(5, json!({"used": 2_000, "window": 1_000_000})),
        ],
    )
    .await;
    assert_eq!(served(&fx).await, cu(2_000, 1_000_000));
}

#[tokio::test]
async fn an_older_report_of_the_same_generation_is_ignored() {
    let fx = Fx::new().await;
    ready(&fx).await;
    send(
        &fx,
        1,
        vec![report(100, json!({"used": 1_000, "window": 1_000_000}))],
    )
    .await;
    send(
        &fx,
        1,
        vec![report(50, json!({"used": 9_000, "window": 1_000_000}))],
    )
    .await;
    assert_eq!(served(&fx).await, cu(1_000, 1_000_000));
}

#[tokio::test]
async fn a_newer_generation_replaces_even_when_its_clock_is_behind() {
    let fx = Fx::new().await;
    ready(&fx).await;
    send(
        &fx,
        1,
        vec![report(100, json!({"used": 1_000, "window": 1_000_000}))],
    )
    .await;
    sqlx::query("UPDATE threads.sandbox SET generation = 2")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let ack = send(
        &fx,
        2,
        vec![report(50, json!({"used": 3_000, "window": 1_000_000}))],
    )
    .await;
    assert!(!ack.stale);
    assert_eq!(served(&fx).await, cu(3_000, 1_000_000));
    // A generation-1 batch can no longer lower it: it is stale.
    let ack = send(
        &fx,
        1,
        vec![report(500, json!({"used": 7_000, "window": 1_000_000}))],
    )
    .await;
    assert!(ack.stale);
    assert_eq!(served(&fx).await, cu(3_000, 1_000_000));
}

#[tokio::test]
async fn a_stale_generation_batch_changes_nothing() {
    let fx = Fx::new().await;
    ready(&fx).await;
    send(
        &fx,
        1,
        vec![report(100, json!({"used": 1_000, "window": 1_000_000}))],
    )
    .await;
    fx.service
        .suspend(&fx.cx(member(1)), "TH-1", None)
        .await
        .unwrap();
    announce(&fx, &["context_v1"]).await;
    let ack = send(
        &fx,
        1,
        vec![report(200, json!({"used": 8_000, "window": 1_000_000}))],
    )
    .await;
    assert!(ack.stale);
    assert_eq!(ack.assigned[0].seq, None);
    assert_eq!(stored(&fx).await, (Some(1_000), Some(1_000_000)));
}

#[tokio::test]
async fn a_report_emits_no_thread_update_and_leaves_the_version() {
    let fx = Fx::new().await;
    ready(&fx).await;
    let version = count(&fx, "SELECT version FROM threads.thread").await;
    let updates = fx.events("threads.thread.updated").await.len();
    send(
        &fx,
        1,
        vec![report(0, json!({"used": 1_000, "window": 1_000_000}))],
    )
    .await;
    send(
        &fx,
        1,
        vec![report(10, json!({"used": 2_000, "window": 1_000_000}))],
    )
    .await;
    assert_eq!(served(&fx).await, cu(2_000, 1_000_000));
    assert_eq!(fx.events("threads.thread.updated").await.len(), updates);
    assert_eq!(
        count(&fx, "SELECT version FROM threads.thread").await,
        version
    );
}

#[tokio::test]
async fn an_unchanged_report_still_moves_its_time_so_a_delayed_older_one_is_ignored() {
    let fx = Fx::new().await;
    ready(&fx).await;
    send(
        &fx,
        1,
        vec![report(0, json!({"used": 1_000, "window": 1_000_000}))],
    )
    .await;
    send(
        &fx,
        1,
        vec![report(20, json!({"used": 1_000, "window": 1_000_000}))],
    )
    .await;
    let at: Timestamp = sqlx::query_scalar("SELECT context_at FROM threads.thread")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(at.as_jiff().as_second(), T0 + 20);
    send(
        &fx,
        1,
        vec![report(10, json!({"used": 5_000, "window": 1_000_000}))],
    )
    .await;
    assert_eq!(served(&fx).await, cu(1_000, 1_000_000));
}

#[tokio::test]
async fn a_report_over_the_limit_or_malformed_is_acknowledged_and_ignored() {
    let fx = Fx::new().await;
    ready(&fx).await;
    send(
        &fx,
        1,
        vec![report(0, json!({"used": 1_000, "window": 1_000_000}))],
    )
    .await;
    for (i, data) in [
        json!({"used": 100_000_001u64}),
        json!({"used": 10, "window": 100_000_001u64}),
        json!({"used": -5}),
        json!({"used": "many"}),
        json!({}),
    ]
    .into_iter()
    .enumerate()
    {
        let ack = send(&fx, 1, vec![report(10 + i as i64, data)]).await;
        assert_eq!(ack.assigned.len(), 1);
        assert_eq!(ack.assigned[0].seq, None);
    }
    assert_eq!(served(&fx).await, cu(1_000, 1_000_000));
}
