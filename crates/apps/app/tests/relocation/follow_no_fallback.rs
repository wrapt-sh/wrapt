//! A move without a kept copy waits for the paired runners (OV4g Group D, plan D5): the
//! moved database is not deleted while a confirmed runner has not acknowledged that Wrapt moved,
//! it is deleted right after the acknowledgement, 24 hours after the new server's confirmation at
//! the latest, and never later than 30 days after the cutover. A kept copy still waits 30 days.

use std::time::Duration;

use jiff::SignedDuration;

use crate::follow::{acknowledge, borrowed, pair, source_settings};
use crate::mv::pg_bin;
use crate::rig::Rig;

async fn deleted(rig: &Rig) -> bool {
    sqlx::query_scalar("SELECT fallback_deleted_at IS NOT NULL FROM relocation.instance")
        .fetch_one(rig.w.t.test.admin())
        .await
        .unwrap()
}

async fn wait_deleted(rig: &Rig) {
    for _ in 0..300 {
        if deleted(rig).await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the copy was not deleted");
}

/// The retention ticks every 100 ms in these tests: this many give it a fair chance to (wrongly)
/// delete.
async fn quiet() {
    tokio::time::sleep(Duration::from_millis(500)).await;
}

fn hours(rig: &Rig, n: i64) {
    rig.w.t.clock.advance(SignedDuration::from_hours(n));
}

async fn paired_rig(bin: &str) -> (Rig, crate::follow::Paired) {
    let settings = source_settings();
    let rig = Rig::with(bin, &borrowed(&settings), &[]).await;
    rig.seed_file().await;
    let runner = pair(&rig, "laptop-1", Some("127.0.0.1:9".parse().unwrap())).await;
    rig.ready().await;
    (rig, runner)
}

#[tokio::test]
async fn the_copy_waits_for_a_confirmed_runner_and_goes_right_after_it_acknowledges() {
    let Some(bin) = pg_bin() else { return };
    let (rig, runner) = paired_rig(&bin).await;
    let moved = rig.switch(false).await;
    assert_eq!(moved["moved"]["commit_acked"], true);
    let stop = rig.start_moved_tasks();
    quiet().await;
    assert!(!deleted(&rig).await, "the runner has not acknowledged");
    // Hours pass but fewer than 24 after the confirmation: still waiting.
    hours(&rig, 23);
    quiet().await;
    assert!(!deleted(&rig).await);

    acknowledge(&rig, runner.id).await;
    wait_deleted(&rig).await;
    stop.cancel();
}
