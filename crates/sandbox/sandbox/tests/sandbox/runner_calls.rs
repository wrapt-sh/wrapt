//! The record of a paired runner's provider calls (ADR-0117 section 5): what a new process may say
//! about the one before it. No time passes in these tests except the one the test sets.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use wrapt_sandbox::{
    control::ControlClock,
    local::{LocalConfig, LocalProvider, RecordedDocker},
    provider::{
        ClaimRequest, ImageChannel, LaunchSettings, Machine, SandboxError, SandboxProvider, Size,
        Workspace, WorkspaceRequest,
    },
    runner::{
        GuardedProvider, Lease, MAX_OPERATION,
        calls::{CallRecord, Computer},
    },
    testing::fake_docker::FakeDocker,
};

/// The time since the computer started, set by the test.
#[derive(Clone, Default)]
struct Uptime(Arc<AtomicU64>);
impl Uptime {
    fn pass(&self, by: Duration) {
        let by = u64::try_from(by.as_millis()).unwrap();
        self.0.fetch_add(by, Ordering::SeqCst);
    }
    fn computer(&self, boot: &str) -> Computer {
        self.named(boot, "machine-1")
    }
    fn named(&self, boot: &str, machine: &str) -> Computer {
        let ms = self.0.clone();
        let uptime = move || Some(Duration::from_millis(ms.load(Ordering::SeqCst)));
        Computer::new(boot, machine, Arc::new(uptime))
    }
}

fn names(record: &CallRecord) -> Option<Vec<String>> {
    record.claim().map(|claim| claim.owners)
}

/// A process that serves with the state folder: its record and the provider it uses.
struct Process {
    record: Arc<CallRecord>,
    provider: GuardedProvider,
}

async fn process(dir: &Path, computer: Computer, owner: &str, docker: &FakeDocker) -> Process {
    let record = CallRecord::open(dir, computer).expect("the folder is free");
    record.serve_as(owner);
    let recorded = RecordedDocker::new(docker.clone(), Some(record.clone()));
    let local = LocalProvider::connect(LocalConfig::default(), recorded)
        .await
        .unwrap();
    let clock = ControlClock::default();
    let lease = Arc::new(Lease::default());
    lease.renewed(clock.now());
    let provider =
        GuardedProvider::new(Arc::new(local), lease, clock).with_record(Some(record.clone()));
    Process { record, provider }
}

impl Process {
    async fn machine(&self) -> (Machine, Workspace) {
        let launch = LaunchSettings {
            size: Size::TwoX8,
            channel: ImageChannel::Stable,
            thread: None,
        };
        let machine = self
            .provider
            .claim(&ClaimRequest {
                token: "claim".parse().unwrap(),
                sandbox: "th-1".parse().unwrap(),
                launch: launch.clone(),
                zone: None,
            })
            .await
            .unwrap();
        let workspace = self
            .provider
            .create_workspace(&WorkspaceRequest {
                token: "workspace".parse().unwrap(),
                sandbox: "th-1".parse().unwrap(),
                zone: machine.zone.clone(),
                size_gb: 10,
                from: None,
                launch,
            })
            .await
            .unwrap();
        (machine, workspace)
    }
}

#[tokio::test]
async fn a_new_process_speaks_for_the_one_before_it_once_that_has_ended() {
    let dir = tempfile::tempdir().unwrap();
    let up = Uptime::default();
    let docker = FakeDocker::default();
    let first = process(dir.path(), up.computer("boot-1"), "cp-1", &docker).await;
    assert_eq!(first.record.claim(), None, "nobody was there before");
    first.machine().await;

    assert!(
        CallRecord::open(dir.path(), up.computer("boot-1")).is_none(),
        "the first process still runs"
    );
    drop(first);
    up.pass(Duration::from_secs(5));
    let second = CallRecord::open(dir.path(), up.computer("boot-1")).unwrap();
    assert_eq!(
        second.claim(),
        None,
        "its own owner is not written down yet"
    );
    second.serve_as("cp-2");
    let claim = second.claim().unwrap();
    assert_eq!(claim.owners, ["cp-1"]);

    // The second one ends before it ever had the lease: the third speaks for both.
    drop(second);
    let third = CallRecord::open(dir.path(), up.computer("boot-1")).unwrap();
    third.serve_as("cp-3");
    assert_eq!(names(&third).unwrap(), ["cp-1", "cp-2"]);
}

/// The core releases a lease only when the former owner has not renewed it since the lock, so the
/// time of the lock must never be later than it was.
#[test]
fn the_lock_is_told_on_the_cores_clock_and_never_too_late() {
    let dir = tempfile::tempdir().unwrap();
    let up = Uptime::default();
    CallRecord::open(dir.path(), up.computer("boot-1"))
        .unwrap()
        .serve_as("cp-1");
    let next = CallRecord::open(dir.path(), up.computer("boot-1")).unwrap();
    next.serve_as("cp-2");
    assert_eq!(next.claim().unwrap().locked_at, None);

    // The core took the request 2 s after the lock, and its answer needs 300 ms.
    let lock: jiff::Timestamp = "2026-12-10T08:00:00Z".parse().unwrap();
    up.pass(Duration::from_millis(2_300));
    next.core_says(lock + Duration::from_secs(2));
    let early = Duration::from_millis(300 + 10);
    assert_eq!(next.claim().unwrap().locked_at, Some(lock - early));

    // The time of the lock stays, also when the clock of the core is set later.
    up.pass(Duration::from_secs(90));
    next.core_says(lock + Duration::from_secs(200));
    assert_eq!(next.claim().unwrap().locked_at, Some(lock - early));
}

/// Ends a process in the middle of `call`, when Docker has it and has not answered.
async fn killed_during_a_stop(
    dir: &Path,
    up: &Uptime,
    docker: &FakeDocker,
) -> wrapt_sandbox::testing::fake_docker::HeldCall {
    let first = process(dir, up.computer("boot-1"), "cp-1", docker).await;
    let (machine, workspace) = first.machine().await;
    let attached = first
        .provider
        .attach(&machine, &workspace.id)
        .await
        .unwrap();
    let held = docker.hold_next_stop().await;
    let provider = first.provider;
    let call = tokio::spawn(async move { provider.detach(&attached, &workspace.id).await });
    held.wait_reached().await;
    call.abort();
    let _ = call.await;
    drop(first.record);
    held
}

#[tokio::test]
async fn a_call_that_may_go_on_in_docker_keeps_the_long_wait() {
    let dir = tempfile::tempdir().unwrap();
    let up = Uptime::default();
    let docker = FakeDocker::default();
    let _held = killed_during_a_stop(dir.path(), &up, &docker).await;

    let second = CallRecord::open(dir.path(), up.computer("boot-1")).unwrap();
    second.serve_as("cp-2");
    claims_after(&second, &up, 2 * MAX_OPERATION);
}

/// `next` claims nothing until `wait` has passed, and then the lease of `cp-1`.
fn claims_after(next: &CallRecord, up: &Uptime, wait: Duration) {
    assert_eq!(next.claim(), None);
    up.pass(wait - Duration::from_millis(1));
    assert_eq!(next.claim(), None);
    up.pass(Duration::from_millis(1));
    assert_eq!(names(next).unwrap(), ["cp-1"], "no call lasts longer");
}

/// The last request of an operation can begin long after its first one, and Docker needs its time
/// for that one too.
#[tokio::test]
async fn a_cleanup_that_begins_just_before_the_bound_has_its_whole_time() {
    let dir = tempfile::tempdir().unwrap();
    let up = Uptime::default();
    let docker = FakeDocker::default();
    let first = process(dir.path(), up.computer("boot-1"), "cp-1", &docker).await;
    let (_, workspace) = first.machine().await;
    docker.hang_helpers().await;
    let removal = docker.hold_next_remove().await;
    let provider = first.provider;
    let copy = tokio::spawn(async move {
        provider
            .snapshot(&workspace.id, &"snapshot".parse().unwrap())
            .await
    });
    docker.helper_started().await;
    // The helper runs into its deadline, and its removal is not answered when the process ends.
    let second_before = MAX_OPERATION - Duration::from_secs(1);
    up.pass(second_before);
    tokio::time::pause();
    removal.wait_reached().await;
    copy.abort();
    let _ = copy.await;
    drop(first.record);

    let second = CallRecord::open(dir.path(), up.computer("boot-1")).unwrap();
    second.serve_as("cp-2");
    up.pass(Duration::from_secs(2));
    assert_eq!(second.claim(), None, "a second after the bound");
    claims_after(
        &second,
        &up,
        2 * MAX_OPERATION - second_before - Duration::from_secs(2),
    );
}

#[test]
fn the_cleanup_after_an_operation_is_a_call_of_its_own() {
    let dir = tempfile::tempdir().unwrap();
    let up = Uptime::default();
    let later = MAX_OPERATION - Duration::from_secs(1);
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let docker = FakeDocker::default();
        let first = process(dir.path(), up.computer("boot-1"), "cp-1", &docker).await;
        let (_, workspace) = first.machine().await;
        docker.hang_helpers().await;
        let token = "snapshot".parse().unwrap();
        let removal = docker.hold_next_remove().await;
        {
            let mut copy = std::pin::pin!(first.provider.snapshot(&workspace.id, &token));
            tokio::select! {
                _ = &mut copy => unreachable!("the helper hangs"),
                () = docker.helper_started() => up.pass(later),
            }
            // The operation is given up here, and a task of its own removes the helper.
        }
        removal.wait_reached().await;
    });
    // The process ends before Docker answers.
    drop(runtime);

    let second = CallRecord::open(dir.path(), up.computer("boot-1")).unwrap();
    second.serve_as("cp-2");
    claims_after(&second, &up, 2 * MAX_OPERATION);
}

/// While the computer sleeps no timer of the process runs, and an operation goes on afterwards:
/// it stops a container before the sleep, and removes it after it. The process ends before Docker
/// answers the removal, or when the operation is over.
async fn slept_during_a_detach(dir: &Path, up: &Uptime, answered: bool) {
    let docker = FakeDocker::default();
    let first = process(dir, up.computer("boot-1"), "cp-1", &docker).await;
    let (machine, workspace) = first.machine().await;
    let attached = first
        .provider
        .attach(&machine, &workspace.id)
        .await
        .unwrap();
    let stop = docker.hold_next_stop().await;
    let provider = first.provider;
    let call = tokio::spawn(async move { provider.detach(&attached, &workspace.id).await });
    stop.wait_reached().await;
    up.pass(MAX_OPERATION);
    let removal = docker.hold_next_remove().await;
    stop.release();
    removal.wait_reached().await;
    if answered {
        removal.release();
        call.await.unwrap().unwrap();
    } else {
        call.abort();
        let _ = call.await;
    }
}

#[tokio::test]
async fn a_change_that_begins_after_the_bound_is_a_call_of_its_own() {
    let dir = tempfile::tempdir().unwrap();
    let up = Uptime::default();
    slept_during_a_detach(dir.path(), &up, false).await;
    let second = CallRecord::open(dir.path(), up.computer("boot-1")).unwrap();
    second.serve_as("cp-2");
    claims_after(&second, &up, 2 * MAX_OPERATION);

    let dir = tempfile::tempdir().unwrap();
    slept_during_a_detach(dir.path(), &up, true).await;
    let second = CallRecord::open(dir.path(), up.computer("boot-1")).unwrap();
    second.serve_as("cp-2");
    assert_eq!(names(&second).unwrap(), ["cp-1"], "both were answered");
}

#[tokio::test]
async fn after_a_restart_of_the_computer_no_call_of_before_goes_on() {
    let dir = tempfile::tempdir().unwrap();
    let up = Uptime::default();
    let docker = FakeDocker::default();
    let _held = killed_during_a_stop(dir.path(), &up, &docker).await;

    let second = CallRecord::open(dir.path(), up.computer("boot-2")).unwrap();
    second.serve_as("cp-2");
    assert_eq!(names(&second).unwrap(), ["cp-1"]);
}

#[tokio::test]
async fn the_record_of_another_machine_says_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let up = Uptime::default();
    CallRecord::open(dir.path(), up.named("boot-1", "machine-1"))
        .unwrap()
        .serve_as("cp-1");
    for boot in ["boot-1", "boot-2"] {
        let copy = CallRecord::open(dir.path(), up.named(boot, "machine-2")).unwrap();
        copy.serve_as("cp-copy");
        assert!(
            !names(&copy)
                .unwrap_or_default()
                .contains(&"cp-1".to_owned())
        );
    }
}

/// What the next process says after `during` ran in the first one, in the same boot.
async fn afterwards<F, Fut>(docker: &FakeDocker, during: F) -> Option<Vec<String>>
where
    F: FnOnce(Process, FakeDocker) -> Fut,
    Fut: Future<Output = Process>,
{
    let dir = tempfile::tempdir().unwrap();
    let up = Uptime::default();
    let first = process(dir.path(), up.computer("boot-1"), "cp-1", docker).await;
    drop(during(first, docker.clone()).await);
    let second = CallRecord::open(dir.path(), up.computer("boot-1")).unwrap();
    second.serve_as("cp-2");
    names(&second)
}

#[tokio::test]
async fn a_refusal_of_docker_is_an_answer_and_a_lost_connection_is_none() {
    let refused = afterwards(&FakeDocker::default(), |first, docker| async move {
        let (machine, workspace) = first.machine().await;
        let machine = first
            .provider
            .attach(&machine, &workspace.id)
            .await
            .unwrap();
        docker.fail_next_stop().await;
        first
            .provider
            .detach(&machine, &workspace.id)
            .await
            .unwrap();
        first
    })
    .await;
    assert_eq!(refused.unwrap(), ["cp-1"]);

    // The process went on for a while, and the call it gave up is still counted.
    let lost = afterwards(&FakeDocker::default(), |first, docker| async move {
        let (machine, workspace) = first.machine().await;
        let machine = first
            .provider
            .attach(&machine, &workspace.id)
            .await
            .unwrap();
        docker.lose_next_stop().await;
        first
            .provider
            .detach(&machine, &workspace.id)
            .await
            .unwrap();
        first.provider.terminate(&machine).await.unwrap();
        first
    })
    .await;
    assert_eq!(lost, None);
}

#[tokio::test]
async fn a_call_that_ran_into_its_deadline_stays_open() {
    let after = afterwards(&FakeDocker::default(), |first, docker| async move {
        let (machine, workspace) = first.machine().await;
        let machine = first
            .provider
            .attach(&machine, &workspace.id)
            .await
            .unwrap();
        let held = docker.hold_next_stop().await;
        tokio::time::pause();
        let error = first.provider.detach(&machine, &workspace.id).await;
        assert!(matches!(error, Err(SandboxError::Timeout(_))), "{error:?}");
        held.release();
        first
    })
    .await;
    assert_eq!(after, None);
}

#[tokio::test]
async fn a_helper_that_still_copies_keeps_its_call_open() {
    let dir = tempfile::tempdir().unwrap();
    let up = Uptime::default();
    let docker = FakeDocker::default();
    let first = process(dir.path(), up.computer("boot-1"), "cp-1", &docker).await;
    let (_, workspace) = first.machine().await;
    docker.hang_helpers().await;
    // Docker answered the start of the helper: no request is in flight when the process ends, and
    // the copy goes on.
    let provider = first.provider;
    let copy = tokio::spawn(async move {
        provider
            .snapshot(&workspace.id, &"snapshot".parse().unwrap())
            .await
    });
    docker.helper_started().await;
    copy.abort();
    let _ = copy.await;
    drop(first.record);

    let second = CallRecord::open(dir.path(), up.computer("boot-1")).unwrap();
    second.serve_as("cp-2");
    assert_eq!(second.claim(), None);
}

/// The process lives on here: it gave the copy up after its deadline, and Docker answered that it
/// does not remove the helper.
#[tokio::test]
async fn a_helper_that_cannot_be_removed_keeps_its_call_open() {
    let after = afterwards(&FakeDocker::default(), |first, docker| async move {
        let (_, workspace) = first.machine().await;
        docker.hang_helpers().await;
        docker.keep_helpers().await;
        let token = "snapshot".parse().unwrap();
        let (copied, ()) = tokio::join!(first.provider.snapshot(&workspace.id, &token), async {
            docker.helper_started().await;
            tokio::time::pause();
        });
        assert!(
            matches!(copied, Err(SandboxError::Timeout(_))),
            "{copied:?}"
        );
        first
    })
    .await;
    assert_eq!(after, None);
}

#[tokio::test]
async fn an_unreadable_record_says_nothing() {
    let whole = {
        let dir = tempfile::tempdir().unwrap();
        CallRecord::open(dir.path(), Uptime::default().computer("boot-1"))
            .unwrap()
            .serve_as("cp-1");
        std::fs::read_to_string(dir.path().join("calls.json")).unwrap()
    };
    let with = |from: &str, to: &str| {
        let changed = whole.replacen(from, to, 1);
        assert_ne!(changed, whole);
        changed
    };
    for (what, text) in [
        ("empty", String::new()),
        ("cut off", whole[..whole.len() / 2].to_owned()),
        ("of a later version", with("\"version\":1", "\"version\":2")),
        ("with a field nobody knows", with("{", "{\"more\":true,")),
        ("without its calls", with("\"calls\"", "\"cals\"")),
    ] {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("calls.json"), text).unwrap();
        let next =
            CallRecord::open(dir.path(), Uptime::default().computer("boot-1")).expect("it opens");
        next.serve_as("cp-2");
        assert_eq!(next.claim(), None, "a record {what}");
    }
}

/// Lets every later write of the record fail: its temporary file cannot be made.
fn break_writes(dir: &Path) {
    std::fs::create_dir(dir.join("calls.json.tmp")).unwrap();
}

#[tokio::test]
async fn a_call_that_cannot_be_written_down_goes_on_and_nobody_speaks_for_it() {
    let dir = tempfile::tempdir().unwrap();
    let up = Uptime::default();
    let docker = FakeDocker::default();
    let first = process(dir.path(), up.computer("boot-1"), "cp-1", &docker).await;
    break_writes(dir.path());
    first.machine().await;
    drop(first);

    std::fs::remove_dir(dir.path().join("calls.json.tmp")).unwrap();
    let second = CallRecord::open(dir.path(), up.computer("boot-1")).unwrap();
    second.serve_as("cp-2");
    assert_eq!(second.claim(), None);
}

#[tokio::test]
async fn a_process_that_cannot_write_its_record_makes_no_claim() {
    let dir = tempfile::tempdir().unwrap();
    let up = Uptime::default();
    CallRecord::open(dir.path(), up.computer("boot-1"))
        .unwrap()
        .serve_as("cp-1");
    break_writes(dir.path());
    let second = CallRecord::open(dir.path(), up.computer("boot-1")).unwrap();
    second.serve_as("cp-2");
    assert_eq!(second.claim(), None);
}

#[tokio::test]
async fn no_call_begins_while_a_wrong_record_can_neither_be_written_nor_removed() {
    let dir = tempfile::tempdir().unwrap();
    let up = Uptime::default();
    let docker = FakeDocker::default();
    let first = process(dir.path(), up.computer("boot-1"), "cp-1", &docker).await;
    // A folder in the place of the file: it can neither be replaced, read nor removed as a file.
    let file = dir.path().join("calls.json");
    std::fs::remove_file(&file).unwrap();
    std::fs::create_dir(&file).unwrap();
    let claim = first
        .provider
        .claim(&ClaimRequest {
            token: "claim".parse().unwrap(),
            sandbox: "th-1".parse().unwrap(),
            launch: LaunchSettings {
                size: Size::TwoX8,
                channel: ImageChannel::Stable,
                thread: None,
            },
            zone: None,
        })
        .await;
    assert!(claim.is_err(), "{claim:?}");
    assert!(
        docker.calls().await.iter().all(|call| !matches!(
            call,
            wrapt_sandbox::testing::fake_docker::DockerCall::CreateNetwork(_)
                | wrapt_sandbox::testing::fake_docker::DockerCall::CreateContainer(_)
        )),
        "nothing reached Docker"
    );
}
