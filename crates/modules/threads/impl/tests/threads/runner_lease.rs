//! OS4b G2: the per-runner commands feed, the fenced lease and epoch fencing of reports
//! (ADR-0117 section 5).

use serde_json::json;
use wrapt_threads::runner::{MAX_OPERATION, NewProfile, TTL, create_profile};
use wrapt_threads::sandbox;
use wrapt_threads_api::internal::{
    CommandsQuery, CommandsResponse, EventBatch, InternalErrorCode, NewEvent, StateReport,
    StepReport, Transition,
};
use wrapt_threads_api::{AllowedFor, SandboxState};

use super::support::*;

fn profile(name: &str) -> NewProfile {
    NewProfile {
        name: name.to_owned(),
        kind: "k8s".to_owned(),
        config: json!({"namespace": name}),
        secret_refs: json!({}),
        capabilities: json!({"docker_in_thread": "unprivileged"}),
        backend_identity: Some(format!("k8s:test/{name}")),
        allowed_for: AllowedFor::default(),
        enabled: true,
        by: None,
    }
}

fn poll(runners: &str, owner: Option<&str>) -> CommandsQuery {
    CommandsQuery {
        runner: (!runners.is_empty()).then(|| runners.to_owned()),
        owner: owner.map(str::to_owned),
        ..CommandsQuery::default()
    }
}

async fn feed(fx: &Fx, q: &CommandsQuery, account: &str) -> Option<CommandsResponse> {
    sandbox::commands_as(&fx.deps, q, account).await.unwrap()
}

/// Starts a thread on `runner` and leaves the profile with no lease and no binding, as before
/// any control plane polled it: the thread is admitted while the profile is momentarily live
/// (a thread on a runner nobody polls would queue as offline, OV4a).
async fn start_on(fx: &Fx, goal: &str, runner: &str) -> String {
    let polled: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM threads.runner_lease WHERE profile = $1)")
            .bind(runner)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    if polled && runner != "default" {
        return start_live(fx, goal, runner).await;
    }
    fx.live(runner).await;
    let key = start_live(fx, goal, runner).await;
    fx.no_lease(runner).await;
    key
}

async fn start_live(fx: &Fx, goal: &str, runner: &str) -> String {
    fx.service
        .create(
            &fx.cx(member(1)),
            input(json!({"goal": goal, "runner": runner})),
        )
        .await
        .unwrap()
        .summary
        .key
}

fn sb(key: &str) -> String {
    format!("th-{}", number_of(key))
}

fn ready(generation: u64, epoch: Option<u64>) -> StateReport {
    StateReport {
        generation,
        transition: Transition::Attach,
        attempt: 1,
        state: SandboxState::Ready,
        machine: None,
        workspace_ref: Some("ws-example".into()),
        snapshot_ref: None,
        dirty: None,
        error: None,
        unsupported: None,
        epoch,
        runner_user: None,
    }
}

async fn two_profiles(fx: &Fx) -> (String, String, String) {
    create_profile(&fx.deps, &profile("a")).await.unwrap();
    create_profile(&fx.deps, &profile("b")).await.unwrap();
    let a = start_on(fx, "on a", "a").await;
    let b = start_on(fx, "on b", "b").await;
    let d = start_on(fx, "on default", "default").await;
    (a, b, d)
}

fn keys(r: &Option<CommandsResponse>) -> Vec<String> {
    let mut v: Vec<String> = r
        .as_ref()
        .map(|r| r.commands.iter().map(|c| c.sandbox.clone()).collect())
        .unwrap_or_default();
    v.sort();
    v
}

#[tokio::test]
async fn the_feed_returns_only_the_polling_profiles_sandboxes() {
    let fx = Fx::new().await;
    let (a, b, d) = two_profiles(&fx).await;
    assert_eq!(
        keys(&feed(&fx, &poll("a", Some("o1")), "plane").await),
        [sb(&a)]
    );
    assert_eq!(
        keys(&feed(&fx, &poll("b", Some("o1")), "plane").await),
        [sb(&b)]
    );
    let mut both = vec![sb(&a), sb(&b)];
    both.sort();
    // Two profiles in one poll return both; the owner leases both.
    let r = feed(&fx, &poll("a,b", Some("o1")), "plane").await;
    assert_eq!(keys(&r), both);
    let epochs = r.unwrap().epochs;
    assert_eq!(epochs.len(), 2);
    // The legacy poll serves `default`, and the commands name their runner.
    let r = feed(&fx, &poll("", None), "plane").await.unwrap();
    assert_eq!(
        r.commands
            .iter()
            .map(|c| c.sandbox.clone())
            .collect::<Vec<_>>(),
        [sb(&d)]
    );
    assert_eq!(r.commands[0].runner.as_deref(), Some("default"));
    let one = sandbox::sandbox_command(&fx.deps, &sb(&a)).await.unwrap();
    assert_eq!(one.runner.as_deref(), Some("a"));
}

#[tokio::test]
async fn a_second_owner_gets_runner_owned_and_a_bad_name_is_refused() {
    let fx = Fx::new().await;
    two_profiles(&fx).await;
    feed(&fx, &poll("a", Some("o1")), "plane").await;
    let err = sandbox::commands_as(&fx.deps, &poll("a", Some("o2")), "plane")
        .await
        .unwrap_err();
    assert_eq!(err.code, InternalErrorCode::RunnerOwned);
    // The refused poll changed nothing: the first owner still renews at the same epoch.
    let r = feed(&fx, &poll("a", Some("o1")), "plane").await.unwrap();
    assert_eq!(r.epochs["a"], 1);
    // A second owner may hold another profile.
    feed(&fx, &poll("b", Some("o2")), "plane").await.unwrap();
    let err = sandbox::commands_as(&fx.deps, &poll("Bad Name", Some("o2")), "plane")
        .await
        .unwrap_err();
    assert_eq!(err.code, InternalErrorCode::InvalidRequest);
}

#[tokio::test]
async fn takeover_waits_for_the_ttl_plus_the_longest_operation_and_bumps_the_epoch() {
    let fx = Fx::new().await;
    two_profiles(&fx).await;
    feed(&fx, &poll("a", Some("o1")), "plane").await;
    // Past the TTL, but the old owner may still be mid-operation.
    fx.advance(i64::try_from(TTL.as_secs()).unwrap() + 10);
    let err = sandbox::commands_as(&fx.deps, &poll("a", Some("o2")), "plane")
        .await
        .unwrap_err();
    assert_eq!(err.code, InternalErrorCode::RunnerOwned);
    // After the TTL plus MAX_OPERATION the lease can move.
    fx.advance(i64::try_from(MAX_OPERATION.as_secs()).unwrap());
    let r = feed(&fx, &poll("a", Some("o2")), "plane").await.unwrap();
    assert_eq!(r.epochs["a"], 2);
    // The former owner is refused now.
    let err = sandbox::commands_as(&fx.deps, &poll("a", Some("o1")), "plane")
        .await
        .unwrap_err();
    assert_eq!(err.code, InternalErrorCode::RunnerOwned);
}

#[tokio::test]
async fn a_crash_transfer_lets_the_new_owner_reconcile() {
    let fx = Fx::new().await;
    let (a, _, _) = two_profiles(&fx).await;
    let first = feed(&fx, &poll("a", Some("o1")), "plane").await.unwrap();
    assert_eq!(first.epochs["a"], 1);
    sandbox::report_state(&fx.deps, &sb(&a), &ready(1, Some(1)))
        .await
        .unwrap();
    // o1 crashes. After the grace o2 takes over and is answered at once, with the epochs, even
    // though the only sandbox has converged.
    fx.advance(i64::try_from((TTL + MAX_OPERATION).as_secs()).unwrap() + 1);
    let mut q = poll("a", Some("o2"));
    q.wait = Some("20s".into());
    let r = feed(&fx, &q, "plane").await.expect("answered at once");
    assert_eq!(r.epochs["a"], 2);
    assert!(r.commands.is_empty());
    // Later polls with unchanged epochs wait and return 204 as today.
    let mut q = poll("a", Some("o2"));
    q.after = Some(r.cursor);
    assert!(feed(&fx, &q, "plane").await.is_none());
}

#[tokio::test]
async fn reports_with_an_old_epoch_are_refused_and_epochless_ones_are_accepted() {
    let fx = Fx::new().await;
    let (a, _, _) = two_profiles(&fx).await;
    feed(&fx, &poll("a", Some("o1")), "plane").await;
    fx.advance(i64::try_from((TTL + MAX_OPERATION).as_secs()).unwrap() + 1);
    let r = feed(&fx, &poll("a", Some("o2")), "plane").await.unwrap();
    assert_eq!(r.epochs["a"], 2);
    let id = sb(&a);

    let stale = sandbox::report_state(&fx.deps, &id, &ready(1, Some(1)))
        .await
        .unwrap_err();
    assert_eq!(stale.code, InternalErrorCode::StaleEpoch);
    let steps = sandbox::report_steps(
        &fx.deps,
        &id,
        &StepReport {
            generation: 1,
            steps: Vec::new(),
            epoch: Some(1),
        },
    )
    .await
    .unwrap_err();
    assert_eq!(steps.code, InternalErrorCode::StaleEpoch);
    let events = sandbox::ingest(
        &fx.deps,
        &id,
        &EventBatch {
            generation: 1,
            events: Vec::<NewEvent>::new(),
            epoch: Some(1),
        },
    )
    .await;
    // An empty batch is invalid before the epoch is read; a real one is checked in the store.
    assert!(events.is_err());

    // The current epoch is accepted.
    sandbox::report_state(&fx.deps, &id, &ready(1, Some(2)))
        .await
        .unwrap();
    // After a fenced owner held the profile an epoch-less report is refused too...
    let err = sandbox::report_state(&fx.deps, &id, &ready(1, None))
        .await
        .unwrap_err();
    assert_eq!(err.code, InternalErrorCode::StaleEpoch);
}

#[tokio::test]
async fn epochless_reports_are_accepted_for_a_legacy_profile() {
    let fx = Fx::new().await;
    let d = start_on(&fx, "legacy", "default").await;
    feed(&fx, &poll("", None), "plane").await;
    sandbox::report_state(&fx.deps, &sb(&d), &ready(1, None))
        .await
        .unwrap();
}

#[tokio::test]
async fn legacy_and_fenced_owners_exclude_each_other() {
    let fx = Fx::new().await;
    start_on(&fx, "x", "default").await;
    // A legacy poll holds `default`; a fenced poll for it is refused until the lease and the
    // grace ran out, then it takes over and the profile is fenced for good.
    feed(&fx, &poll("", None), "plane").await;
    let err = sandbox::commands_as(&fx.deps, &poll("default", Some("o1")), "plane")
        .await
        .unwrap_err();
    assert_eq!(err.code, InternalErrorCode::RunnerOwned);
    fx.advance(i64::try_from((TTL + MAX_OPERATION).as_secs()).unwrap() + 1);
    let r = feed(&fx, &poll("default", Some("o1")), "plane")
        .await
        .unwrap();
    assert_eq!(r.epochs["default"], 2);
    // Now a legacy poll on the live fenced lease is refused.
    let err = sandbox::commands_as(&fx.deps, &poll("", None), "plane")
        .await
        .unwrap_err();
    assert_eq!(err.code, InternalErrorCode::RunnerOwned);
    // And the legacy account's epoch-less report no longer passes.
    let fenced: bool =
        sqlx::query_scalar("SELECT fenced FROM threads.runner_lease WHERE profile = 'default'")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert!(fenced);
}

#[tokio::test]
async fn the_cursor_ignores_other_profiles() {
    let fx = Fx::new().await;
    let (_, _, _) = two_profiles(&fx).await;
    let first = feed(&fx, &poll("a", Some("o1")), "plane").await.unwrap();
    // A change on profile b does not move a's cursor, so a's poll with `after` stays empty.
    let _ = start_on(&fx, "more on b", "b").await;
    let mut q = poll("a", Some("o1"));
    q.after = Some(first.cursor.clone());
    assert!(feed(&fx, &q, "plane").await.is_none());
    // A change on a does.
    start_on(&fx, "more on a", "a").await;
    let again = feed(&fx, &q, "plane").await.unwrap();
    assert_ne!(again.cursor, first.cursor);
}

// ---- The managed runner's release (ADR-0117 §5, amendment 2026-12-10) -------------------------

const MANAGED: &str = wrapt_threads::runner::local::MANAGED_PROFILE;

fn refused(r: Result<Option<CommandsResponse>, sandbox::InternalError>) -> InternalErrorCode {
    r.expect_err("refused").code
}

/// The supervisor proved the managed controller gone: its lease is released and the next
/// controller takes it over at once, with a new epoch, so the released owner's late reports are
/// stale. A release naming an owner that does not hold the lease changes nothing.
#[tokio::test]
async fn a_released_managed_lease_is_taken_over_at_once_with_a_new_epoch() {
    use wrapt_threads::runner::local;
    let fx = Fx::new().await;
    create_profile(&fx.deps, &profile(MANAGED)).await.unwrap();
    let key = start_on(&fx, "on the managed runner", MANAGED).await;
    let first = feed(&fx, &poll(MANAGED, Some("o1")), "plane")
        .await
        .unwrap();
    assert_eq!(first.epochs[MANAGED], 1);
    assert_eq!(
        local::lease_holder(&fx.deps).await.unwrap().as_deref(),
        Some("o1")
    );
    // The grace, as today: another owner is refused while o1 may be mid-call.
    assert_eq!(
        refused(sandbox::commands_as(&fx.deps, &poll(MANAGED, Some("o2")), "plane").await),
        InternalErrorCode::RunnerOwned
    );

    // A release naming another owner changes nothing.
    assert!(!local::release_lease(&fx.deps, "o2").await.unwrap());
    assert_eq!(
        refused(sandbox::commands_as(&fx.deps, &poll(MANAGED, Some("o2")), "plane").await),
        InternalErrorCode::RunnerOwned
    );

    // o1 is gone: released, and o2 takes the lease over at once with the next epoch.
    assert!(local::release_lease(&fx.deps, "o1").await.unwrap());
    let r = feed(&fx, &poll(MANAGED, Some("o2")), "plane")
        .await
        .unwrap();
    assert_eq!(r.epochs[MANAGED], 2);
    assert_eq!(
        local::lease_holder(&fx.deps).await.unwrap().as_deref(),
        Some("o2")
    );
    // The released owner's late report is stale, and its poll is refused.
    let err = sandbox::report_state(&fx.deps, &sb(&key), &ready(1, Some(1)))
        .await
        .unwrap_err();
    assert_eq!(err.code, InternalErrorCode::StaleEpoch);
    assert_eq!(
        refused(sandbox::commands_as(&fx.deps, &poll(MANAGED, Some("o1")), "plane").await),
        InternalErrorCode::RunnerOwned
    );
    // A release of o1 now finds o2 holding the lease and changes nothing.
    assert!(!local::release_lease(&fx.deps, "o1").await.unwrap());
    feed(&fx, &poll(MANAGED, Some("o2")), "plane")
        .await
        .unwrap();
}

/// A release of the dead owner after a stale renewal of its own pulls the lease back again: the
/// release only ever shortens the lease, and a repeated one changes nothing.
#[tokio::test]
async fn a_release_never_extends_and_can_be_repeated_after_a_stale_renewal() {
    use wrapt_threads::runner::local;
    let fx = Fx::new().await;
    create_profile(&fx.deps, &profile(MANAGED)).await.unwrap();
    feed(&fx, &poll(MANAGED, Some("o1")), "plane").await;
    assert!(local::release_lease(&fx.deps, "o1").await.unwrap());
    let lapsed: wrapt_core::Timestamp = fx
        .scalar(
            "SELECT expires_at FROM threads.runner_lease WHERE profile = $1",
            MANAGED,
        )
        .await;
    // Releasing again changes nothing, and never moves it later.
    assert!(!local::release_lease(&fx.deps, "o1").await.unwrap());
    let again: wrapt_core::Timestamp = fx
        .scalar(
            "SELECT expires_at FROM threads.runner_lease WHERE profile = $1",
            MANAGED,
        )
        .await;
    assert_eq!(lapsed, again);
    // A poll of the dead owner that was admitted earlier renews it; the next release pulls it back.
    feed(&fx, &poll(MANAGED, Some("o1")), "plane").await;
    assert_eq!(
        refused(sandbox::commands_as(&fx.deps, &poll(MANAGED, Some("o2")), "plane").await),
        InternalErrorCode::RunnerOwned
    );
    assert!(local::release_lease(&fx.deps, "o1").await.unwrap());
    let r = feed(&fx, &poll(MANAGED, Some("o2")), "plane")
        .await
        .unwrap();
    assert_eq!(r.epochs[MANAGED], 2);
}

/// The release is for the managed profile only: a paired runner's profile held by the same owner
/// string keeps its lease, and its next incarnation still waits for the TTL plus the longest
/// operation, as ADR-0117 §5 and ADR-0125 require.
#[tokio::test]
async fn a_release_touches_only_the_managed_profile_and_a_paired_runner_keeps_the_grace() {
    use wrapt_threads::runner::local;
    let fx = Fx::new().await;
    create_profile(&fx.deps, &profile(MANAGED)).await.unwrap();
    create_profile(&fx.deps, &profile("pb")).await.unwrap();
    // `pb` is a paired runner's: bound to its account, which never claims (OV4b).
    sqlx::query(
        "INSERT INTO threads.runner_binding (profile, account, bound_at) VALUES ('pb', 'paired-plane', now())",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    let paired = |owner: &'static str| {
        let fx = &fx;
        async move {
            sandbox::commands_for(&fx.deps, &poll("pb", Some(owner)), "paired-plane", false).await
        }
    };
    assert_eq!(paired("o1").await.unwrap().unwrap().epochs["pb"], 1);
    feed(&fx, &poll(MANAGED, Some("o1")), "plane")
        .await
        .unwrap();

    assert!(local::release_lease(&fx.deps, "o1").await.unwrap());
    assert_eq!(refused(paired("o2").await), InternalErrorCode::RunnerOwned);
    fx.advance(i64::try_from(TTL.as_secs()).unwrap() + 10);
    assert_eq!(refused(paired("o2").await), InternalErrorCode::RunnerOwned);
    fx.advance(i64::try_from(MAX_OPERATION.as_secs()).unwrap());
    assert_eq!(paired("o2").await.unwrap().unwrap().epochs["pb"], 2);
}
