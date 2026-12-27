//! OS4a: the snapshotless lifecycle through the real command and report path (ADR-0117 section 1,
//! "Planner rules for missing features"): the cold fallback, retained workspaces, reopen.

use wrapt_threads::{sandbox, sweeps};
use wrapt_threads_api::internal::{CommandsQuery, StateReport, Transition, UnsupportedFeature};
use wrapt_threads_api::{
    FinishThread, SandboxDesiredState, SandboxState, ThreadStatus, ThreadsError,
};

use super::support::*;

const DAY: i64 = 24 * 60 * 60;

fn report(generation: u64, transition: Transition, state: SandboxState) -> StateReport {
    StateReport {
        epoch: None,
        runner_user: None,
        generation,
        transition,
        attempt: 1,
        state,
        machine: None,
        workspace_ref: Some("harness-ws-example".into()),
        snapshot_ref: None,
        dirty: None,
        error: None,
        unsupported: None,
    }
}

async fn row(fx: &Fx, key: &str) -> (String, String, i64, bool, bool) {
    sqlx::query_as(
        "SELECT s.state, s.desired_state, s.generation, s.snapshots_unsupported,
                s.workspace_ref IS NOT NULL
         FROM threads.sandbox s JOIN threads.thread t ON t.id = s.thread_id WHERE t.number = $1",
    )
    .bind(number_of(key))
    .fetch_one(fx.test.admin())
    .await
    .unwrap()
}

async fn status(fx: &Fx, key: &str) -> String {
    sqlx::query_scalar("SELECT status FROM threads.thread WHERE number = $1")
        .bind(number_of(key))
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

async fn feed(fx: &Fx) -> Vec<(String, SandboxDesiredState, SandboxState, bool)> {
    sandbox::commands(&fx.deps, &CommandsQuery::default())
        .await
        .unwrap()
        .map(|r| {
            r.commands
                .into_iter()
                .map(|c| (c.sandbox, c.desired, c.state, c.workspace_ref.is_some()))
                .collect()
        })
        .unwrap_or_default()
}

/// A thread that is up, then suspended and reported detached on its workspace.
async fn asleep(fx: &Fx, goal: &str) -> String {
    let key = fx.start(goal).await.summary.key;
    let sandbox_id = format!("th-{}", number_of(&key));
    sandbox::report_state(
        &fx.deps,
        &sandbox_id,
        &report(1, Transition::Attach, SandboxState::Ready),
    )
    .await
    .unwrap();
    fx.service
        .suspend(&fx.cx(member(1)), &key, None)
        .await
        .unwrap();
    sandbox::report_state(
        &fx.deps,
        &sandbox_id,
        &report(2, Transition::Detach, SandboxState::SuspendedHot),
    )
    .await
    .unwrap();
    key
}

#[tokio::test]
async fn an_unsupported_cold_report_returns_the_desired_state_and_stops_tiering_that_sandbox() {
    let fx = Fx::new().await;
    let key = asleep(&fx, "no snapshots").await;
    fx.advance(3 * DAY);
    assert_eq!(sweeps::tiering(&fx.deps).await.unwrap(), 1);
    assert_eq!(row(&fx, &key).await.1, "cold");
    assert!(
        feed(&fx)
            .await
            .iter()
            .any(|c| c.1 == SandboxDesiredState::Cold)
    );

    // The runner stays suspended hot and says why.
    let mut r = report(3, Transition::Observe, SandboxState::SuspendedHot);
    r.unsupported = Some(UnsupportedFeature::Snapshots);
    let ack = sandbox::report_state(&fx.deps, "th-1", &r).await.unwrap();
    assert_eq!(ack.desired, SandboxDesiredState::Suspended);
    let (state, desired, _, unsupported, kept) = row(&fx, &key).await;
    assert_eq!(
        (state.as_str(), desired.as_str()),
        ("suspended_hot", "suspended")
    );
    assert!(unsupported && kept);
    assert_eq!(status(&fx, &key).await, ThreadStatus::Suspended.as_str());
    assert!(
        feed(&fx).await.is_empty(),
        "converged: the command leaves the feed"
    );

    // Later sweeps never ask for cold again.
    for _ in 0..3 {
        fx.advance(3 * DAY);
        assert_eq!(sweeps::tiering(&fx.deps).await.unwrap(), 0);
        assert_eq!(row(&fx, &key).await.1, "suspended");
    }
}

#[tokio::test]
async fn a_supported_sandbox_still_tiers_after_another_reported_unsupported() {
    let fx = Fx::new().await;
    let first = asleep(&fx, "no snapshots").await;
    let second = fx.start("snapshots").await.summary.key;
    sandbox::report_state(
        &fx.deps,
        "th-2",
        &report(1, Transition::Attach, SandboxState::Ready),
    )
    .await
    .unwrap();
    fx.advance(3 * DAY);
    // Only the first is old enough; both are suspended before the sweep.
    fx.service
        .suspend(&fx.cx(member(1)), &second, None)
        .await
        .unwrap();
    sandbox::report_state(
        &fx.deps,
        "th-2",
        &report(2, Transition::Detach, SandboxState::SuspendedHot),
    )
    .await
    .unwrap();
    assert_eq!(sweeps::tiering(&fx.deps).await.unwrap(), 1);
    assert_eq!(row(&fx, &first).await.1, "cold");
    let mut r = report(3, Transition::Observe, SandboxState::SuspendedHot);
    r.unsupported = Some(UnsupportedFeature::Snapshots);
    sandbox::report_state(&fx.deps, "th-1", &r).await.unwrap();

    fx.advance(3 * DAY);
    assert_eq!(sweeps::tiering(&fx.deps).await.unwrap(), 1);
    assert_eq!(row(&fx, &second).await.1, "cold");
    assert_eq!(row(&fx, &first).await.1, "suspended");
    assert!(row(&fx, &first).await.3 && !row(&fx, &second).await.3);
}

#[tokio::test]
async fn the_unsupported_reason_is_ignored_unless_cold_was_asked_and_the_sandbox_is_suspended_hot()
{
    let fx = Fx::new().await;
    let key = asleep(&fx, "still hot").await;
    let mut r = report(2, Transition::Observe, SandboxState::SuspendedHot);
    r.unsupported = Some(UnsupportedFeature::Snapshots);
    sandbox::report_state(&fx.deps, "th-1", &r).await.unwrap();
    let (_, desired, generation, unsupported, _) = row(&fx, &key).await;
    assert_eq!(desired, "suspended");
    assert_eq!(generation, 2, "nothing moved");
    assert!(!unsupported);
}

async fn finish(fx: &Fx, key: &str) {
    fx.service
        .finish(
            &fx.cx(member(1)),
            key,
            FinishThread {
                result: None,
                force: true,
            },
            None,
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn a_finished_sandbox_with_a_kept_workspace_is_converged_until_purged() {
    let fx = Fx::new().await;
    let key = fx.start("retained").await.summary.key;
    sandbox::report_state(
        &fx.deps,
        "th-1",
        &report(1, Transition::Attach, SandboxState::Ready),
    )
    .await
    .unwrap();
    finish(&fx, &key).await;
    assert!(
        feed(&fx)
            .await
            .iter()
            .any(|c| c.1 == SandboxDesiredState::Finished)
    );
    sandbox::report_state(
        &fx.deps,
        "th-1",
        &report(2, Transition::Terminate, SandboxState::Terminated),
    )
    .await
    .unwrap();
    let (state, desired, _, _, kept) = row(&fx, &key).await;
    assert_eq!(
        (state.as_str(), desired.as_str(), kept),
        ("terminated", "finished", true)
    );
    assert!(feed(&fx).await.is_empty(), "retained, not pending");

    fx.advance(30 * DAY);
    assert_eq!(sweeps::tiering(&fx.deps).await.unwrap(), 1);
    assert_eq!(row(&fx, &key).await.1, "purged");
    let listed = feed(&fx).await;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].1, SandboxDesiredState::Purged);
    assert!(listed[0].3, "the workspace is still to be deleted");

    sandbox::report_state(
        &fx.deps,
        "th-1",
        &report(3, Transition::DeleteWorkspace, SandboxState::Terminated),
    )
    .await
    .unwrap();
    assert!(!row(&fx, &key).await.4);
    assert!(feed(&fx).await.is_empty());
}

#[tokio::test]
async fn resume_from_done_reopens_on_the_kept_workspace() {
    let fx = Fx::new().await;
    let key = fx.start("reopen").await.summary.key;
    sandbox::report_state(
        &fx.deps,
        "th-1",
        &report(1, Transition::Attach, SandboxState::Ready),
    )
    .await
    .unwrap();
    finish(&fx, &key).await;
    sandbox::report_state(
        &fx.deps,
        "th-1",
        &report(2, Transition::Terminate, SandboxState::Terminated),
    )
    .await
    .unwrap();
    assert_eq!(status(&fx, &key).await, "done");

    fx.service
        .resume(&fx.cx(member(1)), &key, None)
        .await
        .unwrap();
    assert_eq!(status(&fx, &key).await, "resuming");
    let (state, desired, generation, _, kept) = row(&fx, &key).await;
    assert_eq!(
        (state.as_str(), desired.as_str(), generation),
        ("terminated", "running", 3)
    );
    assert!(kept);
    let finished_at: Option<wrapt_core::Timestamp> =
        sqlx::query_scalar("SELECT finished_at FROM threads.thread WHERE number = 1")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert!(finished_at.is_none(), "a reopened thread is not finished");
    let got = sandbox::commands(&fx.deps, &CommandsQuery::default())
        .await
        .unwrap()
        .expect("the reopen is a command");
    let c = &got.commands[0];
    assert_eq!(c.desired, SandboxDesiredState::Running);
    assert_eq!(c.state, SandboxState::Terminated);
    assert_eq!(c.workspace_ref.as_deref(), Some("harness-ws-example"));
    assert!(c.binding.is_some());

    // The control plane brings it up on the same workspace.
    sandbox::report_state(
        &fx.deps,
        "th-1",
        &report(3, Transition::Attach, SandboxState::Ready),
    )
    .await
    .unwrap();
    assert!(feed(&fx).await.is_empty());
}

#[tokio::test]
async fn resume_from_done_without_a_kept_workspace_is_refused() {
    let fx = Fx::new().await;
    let key = fx.start("snapshotted").await.summary.key;
    sandbox::report_state(
        &fx.deps,
        "th-1",
        &report(1, Transition::Attach, SandboxState::Ready),
    )
    .await
    .unwrap();
    finish(&fx, &key).await;
    // A snapshotting runner deleted the workspace on finish.
    let mut gone = report(2, Transition::DeleteWorkspace, SandboxState::Terminated);
    gone.workspace_ref = None;
    gone.snapshot_ref = Some("harness-snap-example".into());
    sandbox::report_state(&fx.deps, "th-1", &gone)
        .await
        .unwrap();
    let e = fx
        .service
        .resume(&fx.cx(member(1)), &key, None)
        .await
        .unwrap_err();
    assert!(matches!(e, ThreadsError::Conflict(_)), "{e:?}");
    assert_eq!(status(&fx, &key).await, "done");
    assert_eq!(row(&fx, &key).await.1, "finished");
}

#[tokio::test]
async fn resume_from_done_is_refused_once_the_purge_was_requested() {
    let fx = Fx::new().await;
    let key = fx.start("purging").await.summary.key;
    sandbox::report_state(
        &fx.deps,
        "th-1",
        &report(1, Transition::Attach, SandboxState::Ready),
    )
    .await
    .unwrap();
    finish(&fx, &key).await;
    sandbox::report_state(
        &fx.deps,
        "th-1",
        &report(2, Transition::Terminate, SandboxState::Terminated),
    )
    .await
    .unwrap();
    fx.advance(30 * DAY);
    assert_eq!(sweeps::tiering(&fx.deps).await.unwrap(), 1);
    let e = fx
        .service
        .resume(&fx.cx(member(1)), &key, None)
        .await
        .unwrap_err();
    assert!(matches!(e, ThreadsError::Conflict(_)), "{e:?}");
}
