//! The copy a moved source keeps and when it goes (OV4f Group E, plan D12): deleted 30
//! days after the cutover whatever happens to the confirmation, right after it when the
//! administrator kept no copy, or at once by `move delete-fallback`; only the marker remains.

use std::sync::atomic::Ordering;
use std::time::Duration;

use jiff::SignedDuration;
use tokio_util::sync::CancellationToken;
use wrapt_app::relocation::host_cli::run_delete_fallback;

use crate::mv::pg_bin;
use crate::rig::Rig;

const BUCKET: &str = "hns-test-files";

async fn deleted(rig: &Rig) -> bool {
    sqlx::query_scalar("SELECT fallback_deleted_at IS NOT NULL FROM relocation.instance")
        .fetch_one(rig.w.t.test.admin())
        .await
        .unwrap()
}

/// Waits until the copy is deleted.
async fn wait_deleted(rig: &Rig) {
    for _ in 0..300 {
        if deleted(rig).await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the copy was not deleted");
}

/// Nothing of the copy is gone.
async fn assert_kept(rig: &Rig) {
    assert!(!deleted(rig).await);
    let store = &rig.w.t.app.platform.files.store;
    assert!(
        !store
            .list_keys("hns-test-move", "bundles/")
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(store.list_keys(BUCKET, "").await.unwrap(), ["a/report.txt"]);
    let (dk, keys): (bool, bool) = sqlx::query_as(
        "SELECT dk_sealed IS NOT NULL, session_keys_sealed IS NOT NULL FROM relocation.attempt",
    )
    .fetch_one(rig.w.t.test.admin())
    .await
    .unwrap();
    assert!(dk && keys);
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM shell.saved_view")
        .fetch_one(rig.w.t.test.admin())
        .await
        .unwrap();
    assert!(rows > 0);
}

/// Everything of the copy is gone and the marker remains.
async fn assert_gone(rig: &Rig) {
    let store = &rig.w.t.app.platform.files.store;
    assert!(
        store
            .list_keys("hns-test-move", "bundles/")
            .await
            .unwrap()
            .is_empty()
    );
    assert!(store.list_keys(BUCKET, "").await.unwrap().is_empty());
    for bucket in rig.w.t.app.platform.files.inventory.buckets() {
        assert!(
            store.list_keys(&bucket, "").await.unwrap().is_empty(),
            "{bucket}"
        );
    }
    let (dk, keys): (bool, bool) = sqlx::query_as(
        "SELECT dk_sealed IS NOT NULL, session_keys_sealed IS NOT NULL FROM relocation.attempt",
    )
    .fetch_one(rig.w.t.test.admin())
    .await
    .unwrap();
    assert!(
        !dk && !keys,
        "the data key and the session keys are deleted"
    );
    let schemas: Vec<String> = sqlx::query_scalar(
        "SELECT nspname::text FROM pg_namespace \
         WHERE nspname NOT LIKE 'pg\\_%' AND nspname NOT IN ('information_schema', 'public', 'relocation')",
    )
    .fetch_all(rig.w.t.test.admin())
    .await
    .unwrap();
    assert!(
        schemas.is_empty(),
        "every schema but relocation is gone: {schemas:?}"
    );
    let mut files = 0;
    for entry in walk(rig.plugins.path()) {
        files += usize::from(entry.is_file());
    }
    assert_eq!(files, 0, "the plugin files are deleted");
    // The marker remains.
    let (mode, to, cut): (String, Option<String>, bool) =
        sqlx::query_as("SELECT mode, moved_to, cutover_at IS NOT NULL FROM relocation.instance")
            .fetch_one(rig.w.t.test.admin())
            .await
            .unwrap();
    assert_eq!((mode.as_str(), to.is_some(), cut), ("moved", true, true));
}

fn walk(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            out.push(path.clone());
            if path.is_dir() {
                out.extend(walk(&path));
            }
        }
    }
    out
}

fn days(rig: &Rig, n: i64) {
    rig.w.t.clock.advance(SignedDuration::from_hours(24 * n));
}

async fn quiet(ms: u64) {
    tokio::time::sleep(Duration::from_millis(ms)).await;
}

#[tokio::test]
async fn the_copy_is_deleted_after_30_days_when_the_new_server_confirmed() {
    let Some(bin) = pg_bin() else { return };
    let rig = Rig::new(&bin).await;
    rig.seed_file().await;
    rig.ready().await;
    let moved = rig.switch(true).await;
    assert_eq!(moved["moved"]["commit_acked"], true);
    let stop: CancellationToken = rig.start_moved_tasks();

    // Day 29: nothing happens.
    days(&rig, 29);
    quiet(500).await;
    assert_kept(&rig).await;

    // Day 30: the bundle, its key, every object, every schema but `relocation`, the plugin files
    // and the session keys go; the marker stays.
    days(&rig, 1);
    wait_deleted(&rig).await;
    stop.cancel();
    assert_gone(&rig).await;
    let acked: bool =
        sqlx::query_scalar("SELECT commit_acked_at IS NOT NULL FROM relocation.instance")
            .fetch_one(rig.w.t.test.admin())
            .await
            .unwrap();
    assert!(acked);
}

#[tokio::test]
async fn without_a_confirmation_the_copy_and_the_session_keys_are_still_deleted_at_day_30() {
    let Some(bin) = pg_bin() else { return };
    let rig = Rig::new(&bin).await;
    rig.seed_file().await;
    rig.ready().await;
    // The commit never gets through.
    *rig.faults.block.lock().unwrap() = Some(":commit".to_owned());
    let moved = rig.switch(true).await;
    assert_eq!(moved["moved"]["commit_acked"], false);
    let stop = rig.start_moved_tasks();

    days(&rig, 29);
    quiet(600).await;
    assert_kept(&rig).await;
    assert!(
        rig.faults.blocked.load(Ordering::SeqCst) > 1,
        "the commit is retried meanwhile"
    );

    days(&rig, 1);
    wait_deleted(&rig).await;
    assert_gone(&rig).await;
    // The marker records that it was never confirmed, and the retry stopped with the keys.
    let acked: bool =
        sqlx::query_scalar("SELECT commit_acked_at IS NOT NULL FROM relocation.instance")
            .fetch_one(rig.w.t.test.admin())
            .await
            .unwrap();
    assert!(!acked);
    let tries = rig.faults.blocked.load(Ordering::SeqCst);
    quiet(600).await;
    assert_eq!(
        rig.faults.blocked.load(Ordering::SeqCst),
        tries,
        "no commit is sent after day 30"
    );
    stop.cancel();
}

#[tokio::test]
async fn a_move_without_a_kept_copy_deletes_it_right_after_the_confirmation_and_not_before() {
    let Some(bin) = pg_bin() else { return };
    let rig = Rig::new(&bin).await;
    rig.seed_file().await;
    rig.ready().await;
    *rig.faults.block.lock().unwrap() = Some(":commit".to_owned());
    let moved = rig.switch(false).await;
    // The date is the cutover itself; the copy still waits for the confirmation.
    assert_eq!(
        moved["moved"]["fallback_delete_at"],
        moved["moved"]["cutover_at"]
    );
    let stop = rig.start_moved_tasks();
    days(&rig, 1);
    quiet(500).await;
    assert_kept(&rig).await;

    // The new server answers at last: the confirmation, and the copy goes with it.
    *rig.faults.block.lock().unwrap() = None;
    wait_deleted(&rig).await;
    stop.cancel();
    assert_gone(&rig).await;
}

#[tokio::test]
async fn delete_fallback_refuses_before_the_confirmation_unless_told_to_and_works_after_it() {
    let Some(bin) = pg_bin() else { return };
    let rig = Rig::new(&bin).await;
    rig.seed_file().await;
    rig.ready().await;
    *rig.faults.block.lock().unwrap() = Some(":commit".to_owned());
    rig.switch(true).await;
    let tasks = rig.moved_tasks();
    let platform = &rig.w.t.app.platform;
    let (db, clock) = (platform.db.clone(), platform.clock.clone());

    let refused = run_delete_fallback(&tasks, db.clone(), clock.clone(), false)
        .await
        .unwrap_err();
    assert!(refused.contains("--without-confirmation"), "{refused}");
    assert_kept(&rig).await;

    let done = run_delete_fallback(&tasks, db.clone(), clock.clone(), true)
        .await
        .unwrap();
    assert!(done[0].contains("deleted"));
    assert_gone(&rig).await;
    // A second run says it is done.
    assert!(run_delete_fallback(&tasks, db, clock, true).await.is_err());
}

#[tokio::test]
async fn delete_fallback_needs_no_flag_once_the_new_server_confirmed() {
    let Some(bin) = pg_bin() else { return };
    let rig = Rig::new(&bin).await;
    rig.seed_file().await;
    rig.ready().await;
    let moved = rig.switch(true).await;
    assert_eq!(moved["moved"]["commit_acked"], true);
    let tasks = rig.moved_tasks();
    let platform = &rig.w.t.app.platform;
    run_delete_fallback(&tasks, platform.db.clone(), platform.clock.clone(), false)
        .await
        .unwrap();
    assert_gone(&rig).await;
}
