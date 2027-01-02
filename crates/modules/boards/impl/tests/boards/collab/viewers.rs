//! The viewer sampler on the real session path (plan BD7c1 task A2): joins and leaves of the
//! authoritative sessions write buckets, a person with two tabs counts once, and open sessions
//! are sampled again while nothing changes.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use wrapt_boards::ViewerSampler;
use wrapt_boards::collab::{BoardsHooks, NoProjection, collab_config};
use wrapt_collab::contract::Wrapt;
use wrapt_collab::contract::support::Client;
use wrapt_collab::{CollabConfig, CollabDeps, CollabRuntime, NotSaved};

use crate::collab::support::{Fixture, OWNER, READER, WRITER, user};

struct Running {
    rt: CollabRuntime,
    token: CancellationToken,
    task: Option<tokio::task::JoinHandle<Result<(), NotSaved>>>,
}

impl Running {
    async fn start(f: &Fixture, interval: Duration) -> Self {
        let sampler = ViewerSampler::new(f.db().clone(), f.clock());
        let hooks = BoardsHooks::new(Arc::new(NoProjection))
            .with_viewers(sampler)
            .with_report_interval(interval);
        let config = CollabConfig {
            poll_interval: Duration::from_millis(50),
            heartbeat_interval: Duration::from_millis(100),
            flush_interval: Duration::from_millis(60),
            hooks: Some(Arc::new(hooks)),
            ..collab_config(
                Arc::new(NoProjection),
                wrapt_events::Events::builder()
                    .module(wrapt_boards::module_events())
                    .build()
                    .unwrap(),
            )
        };
        let deps = CollabDeps {
            db: f.db().clone(),
            clock: f.clock(),
            store: f.store(),
            authority: f.authority(),
        };
        let rt = CollabRuntime::with_config(deps, config);
        let token = CancellationToken::new();
        let task = {
            let (rt, token) = (rt.clone(), token.clone());
            tokio::spawn(async move { rt.run(token).await })
        };
        for _ in 0..200 {
            if rt.is_leader() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(rt.is_leader());
        Self {
            rt,
            token,
            task: Some(task),
        }
    }

    async fn stop(self) {
        assert_eq!(self.stopped().await, Ok(()));
    }

    async fn stopped(mut self) -> Result<(), NotSaved> {
        self.token.cancel();
        let task = self.task.take().unwrap();
        let ended = tokio::time::timeout(Duration::from_secs(20), task).await;
        ended.unwrap().unwrap()
    }
}

async fn peaks(f: &Fixture, board: Uuid) -> Vec<(i32, i32)> {
    sqlx::query_as(
        "SELECT peak_viewers, peak_editors FROM boards.viewer_sample
         WHERE board_id = $1 ORDER BY bucket_start",
    )
    .bind(board)
    .fetch_all(f.test.admin())
    .await
    .unwrap()
}

async fn eventually<F, Fut>(mut check: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    for _ in 0..200 {
        if check().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("the condition never held");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn joins_and_leaves_write_the_peak_and_one_person_counts_once() {
    let f = Fixture::new().await;
    let board = f.create_doc().await;
    let running = Running::start(&f, Duration::from_secs(3600)).await;

    let mut writer = Client::new(board, user(WRITER));
    writer.join(running.rt.registry(), true, true).await;
    eventually(|| async { peaks(&f, board).await == vec![(1, 1)] }).await;

    // The same person in a second tab is still one viewer.
    let mut second_tab = Client::new(board, user(WRITER));
    second_tab.join(running.rt.registry(), true, true).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(peaks(&f, board).await, vec![(1, 1)]);

    // A reader makes two viewers and one editor.
    let mut reader = Client::new(board, user(READER));
    reader.join(running.rt.registry(), false, true).await;
    eventually(|| async { peaks(&f, board).await == vec![(2, 1)] }).await;

    // A leave never lowers the bucket's peak.
    let handle = reader.handle.clone().unwrap();
    handle.leave(reader.id()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(peaks(&f, board).await, vec![(2, 1)]);

    // Nobody else's board is touched.
    let other = f.create_doc().await;
    assert!(peaks(&f, other).await.is_empty());
    let _ = OWNER;
    running.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn open_sessions_are_sampled_again_without_any_join_or_leave() {
    let f = Fixture::new().await;
    let board = f.create_doc().await;
    let running = Running::start(&f, Duration::from_millis(100)).await;
    let mut writer = Client::new(board, user(WRITER));
    writer.join(running.rt.registry(), true, true).await;
    eventually(|| async { peaks(&f, board).await == vec![(1, 1)] }).await;

    // Forget the sample: only the periodic report can bring it back.
    sqlx::query("DELETE FROM boards.viewer_sample WHERE board_id = $1")
        .bind(board)
        .execute(f.test.admin())
        .await
        .unwrap();
    eventually(|| async { peaks(&f, board).await == vec![(1, 1)] }).await;
    running.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_is_clean_only_when_the_last_sample_is_written() {
    let f = Fixture::new().await;
    let board = f.create_doc().await;
    for in_time in [true, false] {
        let running = Running::start(&f, Duration::from_secs(3600)).await;
        // Something else holds the samples, so that a write has to wait.
        let mut held = f.test.admin().begin().await.unwrap();
        sqlx::query("LOCK TABLE boards.viewer_sample IN ACCESS EXCLUSIVE MODE")
            .execute(&mut *held)
            .await
            .unwrap();
        let mut writer = Client::new(board, user(WRITER));
        writer.join(running.rt.registry(), true, true).await;
        let stopped = tokio::spawn(running.stopped());
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(!stopped.is_finished(), "a write is under way");
        if in_time {
            held.rollback().await.unwrap();
            assert_eq!(stopped.await.unwrap(), Ok(()));
            assert_eq!(peaks(&f, board).await, [(1, 1)]);
        } else {
            let late = stopped.await.unwrap().unwrap_err();
            assert!(late.late_writes, "{late}");
            held.rollback().await.unwrap();
        }
    }
}
