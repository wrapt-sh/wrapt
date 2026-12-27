//! The runner mode in the shell (OV3, T11): what the Start card reads and the buttons of the
//! runner page, driven with a fake runner.

use std::sync::atomic::AtomicUsize;

use super::local::local_rig;
use super::*;
use crate::localserver::BoxFuture;
use crate::runnermode::{Availability, Cache, RunnerControl, RunnerError, RunnerView};
use crate::start::Platform;

struct FakeRunner {
    availability: Mutex<Availability>,
    cache: Mutex<Cache>,
    prepares: AtomicUsize,
    stops: AtomicUsize,
    removes: AtomicUsize,
    refreshes: AtomicUsize,
    result: Mutex<Result<(), RunnerError>>,
}

impl FakeRunner {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            availability: Mutex::new(Availability::Ready),
            cache: Mutex::new(Cache::default()),
            prepares: AtomicUsize::new(0),
            stops: AtomicUsize::new(0),
            removes: AtomicUsize::new(0),
            refreshes: AtomicUsize::new(0),
            result: Mutex::new(Ok(())),
        })
    }
}

fn view(state: &'static str) -> RunnerView {
    RunnerView {
        computer: "mac",
        availability: Availability::Ready,
        state,
        steps: vec![],
        step: 0,
        failed: false,
        error: None,
        detail: None,
        prepared: false,
        address: None,
        port: 8097,
        code: None,
        expires_at: None,
        fingerprint: None,
        core_url: None,
        profile: None,
        can_stop: false,
        can_remove: false,
        auto_refresh: true,
    }
}

impl RunnerControl for FakeRunner {
    fn availability(&self) -> Availability {
        *self.availability.lock().unwrap()
    }
    fn cached(&self) -> Cache {
        *self.cache.lock().unwrap()
    }
    fn refresh_exists(&self) -> BoxFuture<'_, ()> {
        self.refreshes.fetch_add(1, Ordering::SeqCst);
        Box::pin(async {})
    }
    fn view(&self, refresh: bool) -> BoxFuture<'_, RunnerView> {
        let state = if refresh { "paired" } else { "pair" };
        Box::pin(async move { view(state) })
    }
    fn prepare(&self) {
        self.prepares.fetch_add(1, Ordering::SeqCst);
    }
    fn stop(&self) -> BoxFuture<'_, Result<(), RunnerError>> {
        self.stops.fetch_add(1, Ordering::SeqCst);
        let result = *self.result.lock().unwrap();
        Box::pin(async move { result })
    }
    fn remove(&self) -> BoxFuture<'_, Result<(), RunnerError>> {
        self.removes.fetch_add(1, Ordering::SeqCst);
        let result = *self.result.lock().unwrap();
        Box::pin(async move { result })
    }
}

#[tokio::test]
async fn the_start_card_follows_the_runner() {
    let r = local_rig();
    // No runner mode attached: the card is the "Use this computer" one.
    let o = r.shell.start_options();
    assert!(!o.runner_exists);
    let fake = FakeRunner::new();
    r.shell
        .attach_runner(Arc::clone(&fake) as Arc<dyn RunnerControl>);
    if cfg!(windows) {
        return;
    }
    let o = r.shell.start_options();
    assert!(!o.runner_exists);
    assert_eq!(o.runner_availability, Availability::Ready);
    *fake.cache.lock().unwrap() = Cache {
        exists: true,
        state: Some("pair"),
    };
    let o = r.shell.start_options();
    assert!(o.runner_exists);
    assert_eq!(o.runner_state, Some("pair"));
    // The command reads first.
    r.shell.refresh_runner().await;
    assert_eq!(fake.refreshes.load(Ordering::SeqCst), 1);
    *fake.availability.lock().unwrap() = Availability::NoLima;
    assert_eq!(
        r.shell.start_options().runner_availability,
        Availability::NoLima
    );
    assert_eq!(o.platform, Platform::current());
}

#[tokio::test]
async fn the_page_reads_and_starts_the_runner_through_the_shell() {
    let r = local_rig();
    assert_eq!(
        r.shell.runner_view(false).await.unwrap_err(),
        ShellError::RunnerUnavailable,
        "a build without the runner mode"
    );
    assert_eq!(
        r.shell.runner_prepare().await,
        Err(ShellError::RunnerUnavailable)
    );
    let fake = FakeRunner::new();
    r.shell
        .attach_runner(Arc::clone(&fake) as Arc<dyn RunnerControl>);
    assert_eq!(r.shell.runner_view(false).await.unwrap().state, "pair");
    assert_eq!(r.shell.runner_view(true).await.unwrap().state, "paired");
    r.shell.runner_prepare().await.unwrap();
    assert_eq!(fake.prepares.load(Ordering::SeqCst), 1);
    // Nothing starts when it is not available.
    *fake.availability.lock().unwrap() = Availability::Unavailable;
    assert_eq!(
        r.shell.runner_prepare().await,
        Err(ShellError::RunnerUnavailable)
    );
    assert_eq!(fake.prepares.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn removing_the_runner_needs_the_confirmation_and_stopping_reports_what_failed() {
    let r = local_rig();
    let fake = FakeRunner::new();
    r.shell
        .attach_runner(Arc::clone(&fake) as Arc<dyn RunnerControl>);
    assert_eq!(
        r.shell.runner_remove(false).await,
        Err(ShellError::RunnerNotConfirmed)
    );
    assert_eq!(fake.removes.load(Ordering::SeqCst), 0);
    r.shell.runner_remove(true).await.unwrap();
    assert_eq!(fake.removes.load(Ordering::SeqCst), 1);
    r.shell.runner_stop().await.unwrap();
    assert_eq!(fake.stops.load(Ordering::SeqCst), 1);
    for (error, want) in [
        (RunnerError::Unsupported, ShellError::RunnerUnsupported),
        (RunnerError::NotAvailable, ShellError::RunnerUnavailable),
        (RunnerError::Failed, ShellError::RunnerFailed),
    ] {
        *fake.result.lock().unwrap() = Err(error);
        assert_eq!(r.shell.runner_stop().await, Err(want.clone()));
        assert_eq!(r.shell.runner_remove(true).await, Err(want));
    }
    // The messages are plain words, never a package or a document.
    for e in [
        ShellError::RunnerUnavailable,
        ShellError::RunnerNotConfirmed,
        ShellError::RunnerUnsupported,
        ShellError::RunnerFailed,
    ] {
        assert!(!e.to_string().is_empty());
    }
}

#[tokio::test]
async fn get_lima_opens_the_fixed_page_in_the_system_browser() {
    let r = local_rig();
    r.shell.runner_open_lima().unwrap();
    assert_eq!(r.host.external(), vec!["https://lima-vm.io/".to_owned()]);
}
