//! `loops.sync_schedules`: the job converges `jobs.schedule` rows with the loops' state (D2).

use wrapt_core::Ctx;
use wrapt_jobs::{Misfire, Overlap};
use wrapt_loops_api::{CatchUp, LoopDefinition, PauseLoop, SaveDraft};
use wrapt_testkit::jobs::jobs_of_kind;

use super::support::{Fx, cron, digest_def, member, sandbox_def};

fn pause() -> PauseLoop {
    PauseLoop {
        reason: "Hold".into(),
        cancel_running: false,
    }
}

fn cron_def(expr: &str) -> LoopDefinition {
    LoopDefinition {
        triggers: vec![cron(expr)],
        ..sandbox_def("Work.")
    }
}

async fn synced(f: &Fx, key: &str) -> (i64, i64) {
    (
        f.loop_col(key, "schedule_generation")
            .await
            .as_i64()
            .unwrap(),
        f.loop_col(key, "schedule_synced_generation")
            .await
            .as_i64()
            .unwrap(),
    )
}

#[tokio::test]
async fn publish_creates_one_schedule_per_cron_trigger_with_the_documented_shape() {
    let f = Fx::new().await;
    let made = f.create("Fictional", digest_def()).await;
    let key = made.loop_.key.clone();
    let trigger_id: uuid::Uuid = sqlx::query_scalar("SELECT id FROM loops.trigger")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert!(
        f.schedules(&key).await.is_empty(),
        "a draft is not scheduled"
    );
    f.publish(&key).await;
    let report = f.drain().await;
    assert!(report.pending.is_empty(), "{report:?}");
    assert_eq!(report.by_kind.get("loops.sync_schedules"), Some(&1));
    let rows = f.schedules(&key).await;
    assert_eq!(rows.len(), 1);
    let s = &rows[0];
    assert_eq!(s.name, format!("loop-trigger:{trigger_id}"));
    assert_eq!(s.kind, "loops.fire");
    assert_eq!((s.cron.as_str(), s.timezone.as_str()), ("0 8 * * 1", "UTC"));
    assert_eq!(s.args["trigger_id"], trigger_id.to_string());
    assert_eq!(s.args["loop_id"], made.loop_.id.as_uuid().to_string());
    assert_eq!(
        (s.misfire, s.overlap, s.enabled),
        (Misfire::Skip, Overlap::Queue, true)
    );
    assert_eq!(s.owner_ref, key);
    assert_eq!(synced(&f, &key).await, (1, 1));
    // The detail shows the next five fires for the active loop.
    let detail = f.service.get(&f.cx(member(1)), &key).await.unwrap();
    assert_eq!(detail.next_fires.len(), 5);
}

#[tokio::test]
async fn catch_up_last_only_maps_to_run_once() {
    let f = Fx::new().await;
    let mut t = cron("0 9 * * *");
    t.catch_up = Some(CatchUp::LastOnly);
    let key = f
        .create(
            "Fictional",
            LoopDefinition {
                triggers: vec![t],
                ..sandbox_def("Work.")
            },
        )
        .await
        .loop_
        .key;
    f.publish(&key).await;
    f.drain().await;
    assert_eq!(f.schedules(&key).await[0].misfire, Misfire::RunOnce);
}

#[tokio::test]
async fn changing_the_cron_replaces_the_schedule() {
    let f = Fx::new().await;
    let key = f.create("Fictional", cron_def("0 9 * * *")).await.loop_.key;
    f.publish(&key).await;
    f.drain().await;
    let before = f.schedules(&key).await;
    assert_eq!(before[0].cron, "0 9 * * *");
    let me = f.cx(member(1));
    f.service
        .save_draft(
            &me,
            &key,
            SaveDraft {
                definition: cron_def("30 10 * * *"),
                keep_unavailable_plugin_tools: false,
            },
            None,
        )
        .await
        .unwrap();
    // Until the new version is published the old schedule stays.
    f.drain().await;
    assert_eq!(f.schedules(&key).await[0].cron, "0 9 * * *");
    f.publish_as(&me, &key).await.unwrap();
    f.drain().await;
    let after = f.schedules(&key).await;
    assert_eq!(after.len(), 1, "the old trigger's row is deleted");
    assert_eq!(after[0].cron, "30 10 * * *");
    assert_ne!(after[0].name, before[0].name);
    assert_eq!(synced(&f, &key).await, (2, 2));
}

#[tokio::test]
async fn pause_resume_and_archive_delete_and_recreate_the_rows() {
    let f = Fx::new().await;
    let key = f.create("Fictional", cron_def("0 9 * * *")).await.loop_.key;
    f.publish(&key).await;
    f.drain().await;
    assert_eq!(f.schedules(&key).await.len(), 1);
    let me = f.cx(member(1));

    f.service.pause(&me, &key, pause(), None).await.unwrap();
    f.drain().await;
    assert!(
        f.schedules(&key).await.is_empty(),
        "paused loops are not scheduled"
    );

    f.service.resume(&me, &key, None).await.unwrap();
    f.drain().await;
    assert_eq!(
        f.schedules(&key).await.len(),
        1,
        "resume recreates the schedule"
    );

    f.service.archive(&me, &key, None).await.unwrap();
    f.drain().await;
    assert!(f.schedules(&key).await.is_empty());
    assert_eq!(synced(&f, &key).await, (4, 4));
}

#[tokio::test]
async fn the_sync_is_idempotent_and_survives_a_rerun() {
    let f = Fx::new().await;
    let key = f.create("Fictional", cron_def("0 9 * * *")).await.loop_.key;
    f.publish(&key).await;
    f.drain().await;
    let first = f.schedules(&key).await;
    // Run the same sync again directly, twice: nothing changes.
    let cx = Ctx::system("loops.tests", f.clock.clone());
    let loop_id: uuid::Uuid = sqlx::query_scalar("SELECT id FROM loops.loop")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    for _ in 0..2 {
        // Enqueue a duplicate-generation job by hand, as a retry after a lost commit would.
        let mut tx = f.tx().await;
        f.jobs
            .enqueue(
                &mut tx,
                wrapt_jobs::JobDraft::new(
                    "loops.sync_schedules",
                    &serde_json::json!({"loop_id": loop_id, "generation": 1}),
                ),
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
        f.drain().await;
    }
    let _ = cx;
    assert_eq!(f.schedules(&key).await, first);
}

#[tokio::test]
async fn a_publish_committed_while_a_sync_is_pending_ends_with_the_new_schedule() {
    let f = Fx::new().await;
    let key = f.create("Fictional", cron_def("0 9 * * *")).await.loop_.key;
    f.publish(&key).await; // generation 1 sync pending, not run
    let me = f.cx(member(1));
    f.service
        .save_draft(
            &me,
            &key,
            SaveDraft {
                definition: cron_def("15 11 * * *"),
                keep_unavailable_plugin_tools: false,
            },
            None,
        )
        .await
        .unwrap();
    f.publish_as(&me, &key).await.unwrap(); // generation 2
    f.service.pause(&me, &key, pause(), None).await.unwrap(); // generation 3
    f.service.resume(&me, &key, None).await.unwrap(); // generation 4
    assert_eq!(
        jobs_of_kind(&f.jobs, f.test.db(), "loops.sync_schedules")
            .await
            .unwrap()
            .len(),
        4
    );
    f.drain().await;
    let rows = f.schedules(&key).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].cron, "15 11 * * *");
    assert_eq!(synced(&f, &key).await, (4, 4));
}

#[tokio::test]
async fn the_sync_does_nothing_while_the_module_is_switched_off() {
    let f = Fx::new().await;
    let key = f.create("Fictional", cron_def("0 9 * * *")).await.loop_.key;
    f.publish(&key).await;
    f.gate(false).await;
    f.drain().await;
    assert!(f.schedules(&key).await.is_empty());
    assert_eq!(synced(&f, &key).await, (1, 0), "the watermark still lags");
    // Switched on again, the next sync catches up from state.
    f.gate(true).await;
    f.service
        .pause(&f.cx(member(1)), &key, pause(), None)
        .await
        .unwrap();
    f.service
        .resume(&f.cx(member(1)), &key, None)
        .await
        .unwrap();
    f.drain().await;
    assert_eq!(f.schedules(&key).await.len(), 1);
    assert_eq!(synced(&f, &key).await, (3, 3));
}

#[tokio::test]
async fn the_fire_job_is_registered_and_ignores_an_unknown_loop() {
    let f = Fx::new().await;
    let key = f.create("Fictional", cron_def("0 9 * * *")).await.loop_.key;
    f.publish(&key).await;
    f.drain().await;
    let mut tx = f.tx().await;
    f.jobs
        .enqueue(
            &mut tx,
            wrapt_jobs::JobDraft::new(
                "loops.fire",
                &serde_json::json!({
                    "trigger_id": uuid::Uuid::now_v7(),
                    "loop_id": uuid::Uuid::now_v7(),
                    "fire_at": "2026-10-26T09:00:00Z",
                }),
            ),
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let report = f.drain().await;
    assert_eq!(report.by_kind.get("loops.fire"), Some(&1), "{report:?}");
    assert_eq!(report.discarded, 0);
    let runs: i64 = sqlx::query_scalar("SELECT count(*) FROM loops.run")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(runs, 0);
}

/// M1, exact form: a sync job has read the loop's state but not yet written the schedules
/// when a publish with a new cron commits. The newer generation gets its own job, which runs
/// after the first, so the schedule ends with the new cron and the loop's synced generation is
/// the latest one.
#[tokio::test]
async fn a_publish_committed_while_a_sync_is_in_flight_wins() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use tokio::sync::Notify;

    let reached = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let calls = Arc::new(AtomicUsize::new(0));
    let hook: wrapt_loops::SyncHook = {
        let (reached, release, calls) = (reached.clone(), release.clone(), calls.clone());
        Arc::new(move |_loop_id| {
            let (reached, release, calls) = (reached.clone(), release.clone(), calls.clone());
            Box::pin(async move {
                // Only the first job is held between its read and its writes.
                if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                    reached.notify_one();
                    release.notified().await;
                }
            })
        })
    };
    let f = Fx::with_hooks(wrapt_loops::Hooks {
        after_sync_read: Some(hook),
        ..wrapt_loops::Hooks::default()
    })
    .await;
    let me = f.cx(member(1));
    let key = f.create("Fictional", cron_def("0 9 * * *")).await.loop_.key;
    f.publish(&key).await;

    let racing = async {
        reached.notified().await;
        // The first job holds generation 1's state. Publish the new cron now.
        f.service
            .save_draft(
                &me,
                &key,
                SaveDraft {
                    definition: cron_def("30 10 * * *"),
                    keep_unavailable_plugin_tools: false,
                },
                None,
            )
            .await
            .unwrap();
        f.publish_as(&me, &key).await.unwrap();
        assert_eq!(
            synced(&f, &key).await,
            (2, 0),
            "nothing has been written yet"
        );
        release.notify_one();
    };
    let ((), _report) = tokio::join!(racing, f.drain());
    // The second generation's job may still be waiting behind the first.
    f.drain().await;

    let rows = f.schedules(&key).await;
    assert_eq!(rows.len(), 1, "only the new trigger is scheduled");
    assert_eq!(rows[0].cron, "30 10 * * *");
    assert_eq!(synced(&f, &key).await, (2, 2));
    assert_eq!(calls.load(Ordering::SeqCst), 2, "one job per generation");
}
