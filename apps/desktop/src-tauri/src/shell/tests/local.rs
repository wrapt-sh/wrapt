//! The local Wrapt in the shell (OV3, G3a): the entry, opening it, the Start choice, the removal
//! and the supporting commands, driven with a fake supervisor.

use std::sync::atomic::AtomicUsize;

use super::*;
use crate::localserver::{BoxFuture, ReadyHook, Record, State, home_of};
use crate::shell::local::{
    LocalOpen, POSTGRES_DOWNLOAD_LINUX, POSTGRES_DOWNLOAD_MAC, SETUP_NEW_PATH, local_name,
};

pub(super) const URL: &str = "http://127.0.0.1:7300";

// --- the fake supervisor ---

pub(super) enum Script {
    Ready(&'static str),
    Fail(State),
}

struct FakeLocalInner {
    state: State,
    script: Option<Script>,
    hook: Option<ReadyHook>,
}

pub(super) struct FakeLocal {
    inner: Mutex<FakeLocalInner>,
    available: AtomicBool,
    starts: AtomicUsize,
    retries: AtomicUsize,
    stops: AtomicUsize,
    /// Open (`true`) unless a test holds the start: `settled` then waits until it is released,
    /// as a real start that takes a while.
    gate: tokio::sync::watch::Sender<bool>,
    /// How many `settled` calls waited at a closed gate.
    waited: AtomicUsize,
}

impl FakeLocal {
    pub(super) fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(FakeLocalInner {
                state: State::Stopped,
                script: None,
                hook: None,
            }),
            available: AtomicBool::new(true),
            starts: AtomicUsize::new(0),
            retries: AtomicUsize::new(0),
            stops: AtomicUsize::new(0),
            gate: tokio::sync::watch::Sender::new(true),
            waited: AtomicUsize::new(0),
        })
    }
    /// The next `settled` waits until [`Self::release`].
    pub(super) fn hold(&self) {
        self.gate.send_replace(false);
    }
    pub(super) fn release(&self) {
        self.gate.send_replace(true);
    }
    pub(super) fn waited(&self) -> usize {
        self.waited.load(Ordering::SeqCst)
    }
    pub(super) fn set_state(&self, state: State) {
        self.inner.lock().unwrap().state = state;
    }
    pub(super) fn script(&self, script: Script) {
        self.inner.lock().unwrap().script = Some(script);
    }
    pub(super) fn set_available(&self, available: bool) {
        self.available.store(available, Ordering::SeqCst);
    }
    pub(super) fn starts(&self) -> usize {
        self.starts.load(Ordering::SeqCst)
    }
    pub(super) fn retries(&self) -> usize {
        self.retries.load(Ordering::SeqCst)
    }
    pub(super) fn stops(&self) -> usize {
        self.stops.load(Ordering::SeqCst)
    }
    /// A `ready` event, as the real supervisor handles it: the hook first, then the state.
    pub(super) fn emit_ready(&self, url: &str) -> State {
        let mut inner = self.inner.lock().unwrap();
        let state = match Origin::parse(url) {
            Err(_) => State::Failed {
                code: "origin_refused".into(),
                message: String::new(),
                port: None,
                found: None,
            },
            Ok(origin) => match inner.hook.as_ref().map_or(Ok(()), |hook| hook(&origin)) {
                Ok(()) => State::Ready {
                    url: origin.as_str().to_owned(),
                },
                Err(code) => State::Failed {
                    code: code.into(),
                    message: String::new(),
                    port: None,
                    found: None,
                },
            },
        };
        inner.state = state.clone();
        state
    }
    pub(super) fn begin(&self) {
        let mut inner = self.inner.lock().unwrap();
        if inner.state == State::Stopped {
            inner.state = State::Starting { progress: vec![] };
        }
    }
}

impl LocalControl for FakeLocal {
    fn available(&self) -> bool {
        self.available.load(Ordering::SeqCst)
    }
    fn state(&self) -> State {
        self.inner.lock().unwrap().state.clone()
    }
    fn start(&self) {
        self.starts.fetch_add(1, Ordering::SeqCst);
        self.begin();
    }
    fn retry(&self) {
        self.retries.fetch_add(1, Ordering::SeqCst);
        self.begin();
    }
    fn stop(&self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            self.stops.fetch_add(1, Ordering::SeqCst);
            self.set_state(State::Stopped);
        })
    }
    fn settled(&self) -> BoxFuture<'_, State> {
        Box::pin(async move {
            let mut gate = self.gate.subscribe();
            if !*gate.borrow_and_update() {
                self.waited.fetch_add(1, Ordering::SeqCst);
                let _ = gate.wait_for(|open| *open).await;
            }
            let script = {
                let mut inner = self.inner.lock().unwrap();
                if matches!(inner.state, State::Starting { .. }) {
                    inner.script.take()
                } else {
                    None
                }
            };
            match script {
                Some(Script::Ready(url)) => {
                    self.emit_ready(url);
                }
                Some(Script::Fail(state)) => self.set_state(state),
                None => {}
            }
            self.state()
        })
    }
    fn set_ready_hook(&self, hook: ReadyHook) {
        self.inner.lock().unwrap().hook = Some(hook);
    }
}

// --- the rig ---

pub(super) struct LocalRig {
    pub(super) shell: Arc<TestShell<SharedTokens>>,
    pub(super) api: FakeApi,
    pub(super) host: FakeHost,
    pub(super) tokens: Arc<MemoryTokenStore>,
    pub(super) fake: Arc<FakeLocal>,
    pub(super) dir: tempfile::TempDir,
    /// The shell's clock.
    pub(super) clock: Arc<AtomicU64>,
}

pub(super) fn local_rig() -> LocalRig {
    let dir = tempfile::tempdir().unwrap();
    let store = InstanceStore::open(dir.path().join("instances.json")).unwrap();
    let api = FakeApi::new();
    let host = FakeHost::default();
    let tokens = Arc::new(MemoryTokenStore::new());
    let clock = Arc::new(AtomicU64::new(1000));
    let c = Arc::clone(&clock);
    let shell = Arc::new(Shell::new(
        api.clone(),
        SharedTokens(Arc::clone(&tokens)),
        host.clone(),
        store,
        dir.path().to_path_buf(),
        SHELL_VERSION,
        Box::new(move || c.load(Ordering::SeqCst)),
    ));
    let fake = FakeLocal::new();
    shell.attach_local_server(Arc::clone(&fake) as Arc<dyn LocalControl>);
    LocalRig {
        shell,
        api,
        host,
        tokens,
        fake,
        dir,
        clock,
    }
}

impl LocalRig {
    pub(super) fn home(&self) -> PathBuf {
        home_of(self.dir.path())
    }
    /// The record and the home on disk, as after a first start.
    pub(super) fn record(&self, entry_created: bool) {
        let mut record = Record::new(self.dir.path(), 1);
        record.entry_created = entry_created;
        record.save(self.dir.path()).unwrap();
        std::fs::create_dir_all(self.home().join("logs")).unwrap();
    }
    pub(super) fn stored(&self) -> Option<Record> {
        Record::load(self.dir.path())
    }
    /// A running local server and its entry; returns the entry's id.
    pub(super) fn entry(&self) -> String {
        self.record(false);
        self.fake.emit_ready(URL);
        self.shell
            .instances()
            .into_iter()
            .find(|i| i.local)
            .unwrap()
            .id
    }
    pub(super) fn local_entries(&self) -> Vec<Instance> {
        self.shell
            .instances()
            .into_iter()
            .filter(|i| i.local)
            .collect()
    }
}

pub(super) fn failed(code: &str) -> State {
    State::Failed {
        code: code.into(),
        message: "m".into(),
        port: None,
        found: None,
    }
}

// --- T6b: the record ---

#[tokio::test]
async fn at_app_start_the_supervisor_runs_when_the_record_and_its_home_exist_with_no_entry() {
    let r = local_rig();
    r.shell.start_local_at_launch();
    assert_eq!(r.fake.starts(), 0, "no record");

    Record::new(r.dir.path(), 1).save(r.dir.path()).unwrap();
    r.shell.start_local_at_launch();
    assert_eq!(r.fake.starts(), 0, "the home is not on disk");

    std::fs::create_dir_all(r.home()).unwrap();
    r.fake.set_available(false);
    r.shell.start_local_at_launch();
    assert_eq!(r.fake.starts(), 0, "no server in this build");

    r.fake.set_available(true);
    r.shell.start_local_at_launch();
    assert_eq!(r.fake.starts(), 1);
    assert!(r.shell.instances().is_empty(), "no entry points at it");
}

#[tokio::test]
async fn removing_the_local_entry_from_the_list_leaves_the_server_and_the_record() {
    let r = local_rig();
    let id = r.entry();
    r.shell.remove_instance(&id).await.unwrap();
    assert!(r.shell.instances().is_empty());
    assert_eq!(r.fake.stops(), 0, "the server keeps running");
    assert!(r.stored().is_some());
    assert!(r.home().is_dir());
    // A later ready does not bring the entry back (it was created once).
    r.fake.emit_ready(URL);
    assert!(r.shell.instances().is_empty());
}

#[tokio::test]
async fn remove_wrapt_on_this_mac_without_confirmation_changes_nothing() {
    let r = local_rig();
    let id = r.entry();
    assert_eq!(
        r.shell.remove_local_server(false).await,
        Err(ShellError::NotConfirmed)
    );
    assert_eq!(r.fake.stops(), 0);
    assert!(r.stored().is_some());
    assert!(r.home().is_dir());
    assert!(r.shell.instances().iter().any(|i| i.id == id));
}

#[tokio::test]
async fn confirmed_removal_stops_the_server_deletes_the_home_and_the_record_and_the_entry() {
    let r = local_rig();
    let id = r.entry();
    r.tokens
        .set(&id, &Secret::new("pat-secret-value".into()))
        .unwrap();
    std::fs::write(r.home().join("server.env"), "x").unwrap();
    r.shell.remove_local_server(true).await.unwrap();
    assert_eq!(r.fake.stops(), 1);
    assert!(!r.home().exists());
    assert!(r.stored().is_none());
    assert!(r.shell.instances().is_empty());
    assert!(
        r.tokens.get(&id).unwrap().is_none(),
        "the credential is gone"
    );
    let events = r.host.events();
    assert!(events.contains(&format!("close:{id}")), "{events:?}");
    assert!(events.contains(&format!("clear:{id}")), "{events:?}");
}

#[tokio::test]
async fn confirmed_removal_leaves_a_re_pointed_entry_alone() {
    let r = local_rig();
    let id = r.entry();
    lock(&r.shell.store).clear_local(&id).unwrap();
    r.shell.remove_local_server(true).await.unwrap();
    assert_eq!(r.fake.stops(), 1);
    assert!(!r.home().exists());
    assert!(r.stored().is_none());
    let left = r.shell.instances();
    assert_eq!(left.len(), 1, "the re-pointed entry stays");
    assert_eq!(left[0].id, id);
    assert!(!left[0].local);
}

#[tokio::test]
async fn a_record_that_names_another_home_is_never_deleted_from() {
    let r = local_rig();
    let elsewhere = tempfile::tempdir().unwrap();
    std::fs::write(elsewhere.path().join("precious"), "x").unwrap();
    std::fs::write(
        r.dir.path().join("localserver.json"),
        format!(
            r#"{{"home":"{}","created_at":1}}"#,
            elsewhere.path().display()
        ),
    )
    .unwrap();
    r.shell.remove_local_server(true).await.unwrap();
    assert!(elsewhere.path().join("precious").is_file());
}

// --- T7: the entry ---

#[tokio::test]
async fn the_local_entry_is_created_once_on_the_first_ready() {
    let r = local_rig();
    r.record(false);
    let first = r.fake.emit_ready(URL);
    assert_eq!(first, State::Ready { url: URL.into() });
    let entries = r.local_entries();
    assert_eq!(entries.len(), 1);
    let entry = entries[0].clone();
    assert_eq!(entry.name, local_name());
    assert_eq!(entry.origin.as_str(), URL);
    assert!(r.stored().unwrap().entry_created);

    // A second ready with the same origin changes nothing.
    r.shell.open_instance(&entry.id, None).await.unwrap();
    let used = r.shell.instances()[0].last_used;
    r.fake.emit_ready(URL);
    assert_eq!(r.shell.instances().len(), 1);
    assert_eq!(
        r.shell.instances()[0],
        Instance {
            last_used: used,
            ..entry
        }
    );
}

#[tokio::test]
async fn the_name_is_this_mac_on_macos_and_this_computer_elsewhere() {
    assert_eq!(
        local_name(),
        if cfg!(target_os = "macos") {
            "This Mac"
        } else {
            "This computer"
        }
    );
}

#[tokio::test]
async fn a_different_origin_is_refused_and_the_entry_does_not_change() {
    let r = local_rig();
    r.entry();
    let before = r.shell.instances();
    let state = r.fake.emit_ready("http://127.0.0.1:7301");
    assert!(matches!(&state, State::Failed { code, .. } if code == "origin_changed"));
    assert_eq!(r.shell.instances(), before);
}

#[tokio::test]
async fn an_address_that_is_not_loopback_http_never_creates_an_entry() {
    let r = local_rig();
    r.record(false);
    let state = r.fake.emit_ready("https://work.example");
    assert!(matches!(&state, State::Failed { code, .. } if code == "origin_refused"));
    assert!(r.shell.instances().is_empty());
    assert!(!r.stored().unwrap().entry_created);
}

#[tokio::test]
async fn a_ready_with_no_record_creates_no_entry() {
    let r = local_rig();
    r.fake.emit_ready(URL);
    assert!(r.shell.instances().is_empty());
}

#[tokio::test]
async fn an_entry_for_the_same_address_added_by_hand_is_not_duplicated() {
    let r = local_rig();
    r.shell.add_instance("By hand", URL).await.unwrap();
    r.record(false);
    r.fake.emit_ready(URL);
    assert_eq!(r.shell.instances().len(), 1);
    assert!(r.local_entries().is_empty());
}

// --- T7: opening ---

#[tokio::test]
async fn opening_a_local_entry_waits_for_ready_then_runs_the_version_guard() {
    let r = local_rig();
    let id = r.entry();
    r.fake.set_state(State::Starting { progress: vec![] });
    r.fake.script(Script::Ready(URL));
    // A server too new for this app: the guard blocks after the wait.
    r.api.set_min("99.0.0");
    assert_eq!(
        r.shell.open_instance(&id, None).await.unwrap(),
        Opened::Blocked
    );
    assert_eq!(
        r.host.pages(),
        vec![
            Page::Starting,
            Page::UpdateRequired {
                required: "99.0.0".into(),
                current: SHELL_VERSION.into()
            }
        ]
    );
    assert!(r.host.shown().is_empty());
    assert_eq!(r.api.version_calls(), 1);
}

#[tokio::test]
async fn a_local_entry_opens_after_the_wait_in_place_of_the_starting_page() {
    let r = local_rig();
    let id = r.entry();
    r.fake.set_state(State::Starting { progress: vec![] });
    r.fake.script(Script::Ready(URL));
    assert_eq!(
        r.shell.open_instance(&id, None).await.unwrap(),
        Opened::Shown
    );
    assert_eq!(r.host.pages(), vec![Page::Starting]);
    assert_eq!(
        r.host.shown(),
        vec![(window_label(&id), "http://127.0.0.1:7300/".into())]
    );
    assert!(
        r.host.external().is_empty(),
        "no automatic sign-in on the local entry"
    );
}

#[tokio::test]
async fn a_ready_server_opens_with_no_starting_page() {
    let r = local_rig();
    let id = r.entry();
    assert_eq!(
        r.shell.open_instance(&id, None).await.unwrap(),
        Opened::Shown
    );
    assert!(r.host.pages().is_empty());
    assert_eq!(r.host.shown().len(), 1);
}

#[tokio::test]
async fn opening_while_failed_shows_the_failed_page_and_loads_nothing() {
    let r = local_rig();
    let id = r.entry();
    r.fake.set_state(failed("port_in_use"));
    assert_eq!(
        r.shell.open_instance(&id, None).await.unwrap(),
        Opened::Blocked
    );
    assert_eq!(r.host.pages(), vec![Page::ServerFailed]);
    assert!(r.host.shown().is_empty());
    assert_eq!(r.api.version_calls(), 0);

    // A failure while waiting is the same.
    r.fake.set_state(State::Starting { progress: vec![] });
    r.fake.script(Script::Fail(failed("server_failed")));
    assert_eq!(
        r.shell.open_instance(&id, None).await.unwrap(),
        Opened::Blocked
    );
    assert_eq!(
        r.host.pages(),
        vec![Page::ServerFailed, Page::Starting, Page::ServerFailed]
    );
}

#[tokio::test]
async fn a_stopped_server_with_a_record_is_started_by_the_open() {
    let r = local_rig();
    let id = r.entry();
    r.fake.set_state(State::Stopped);
    r.fake.script(Script::Ready(URL));
    assert_eq!(
        r.shell.open_instance(&id, None).await.unwrap(),
        Opened::Shown
    );
    assert_eq!(r.fake.starts(), 1);

    // Without its record there is nothing to start.
    r.fake.set_state(State::Stopped);
    std::fs::remove_file(r.dir.path().join("localserver.json")).unwrap();
    assert_eq!(
        r.shell.open_instance(&id, None).await.unwrap(),
        Opened::Blocked
    );
    assert_eq!(r.fake.starts(), 1);
    assert_eq!(r.host.pages().last(), Some(&Page::ServerFailed));
}

#[tokio::test]
async fn another_entry_opens_as_before_and_never_waits_for_the_local_server() {
    let r = local_rig();
    r.entry();
    r.fake.set_state(State::Starting { progress: vec![] });
    let other = r
        .shell
        .add_instance("Work", "https://work.example")
        .await
        .unwrap();
    assert_eq!(
        r.shell.open_instance(&other.id, None).await.unwrap(),
        Opened::Shown
    );
    assert!(r.host.pages().is_empty());
    // The sign-in still starts for it, as before.
    assert!(
        r.host.external()[0].starts_with("https://work.example/auth/desktop/authorize?"),
        "{:?}",
        r.host.external()
    );
}

// --- the Start choice ---

#[tokio::test]
async fn the_start_choice_sets_up_a_record_and_opens_setup_new() {
    let r = local_rig();
    r.fake.script(Script::Ready(URL));
    r.shell.start_local_server().await.unwrap();
    let record = r.stored().expect("the record");
    assert_eq!(record.home, home_of(r.dir.path()));
    assert_eq!(record.created_at, 1000);
    assert!(record.entry_created);
    assert_eq!(r.fake.retries(), 1);
    assert_eq!(r.host.pages(), vec![Page::Starting]);
    assert_eq!(
        r.host.shown(),
        vec![(
            window_label(&r.local_entries()[0].id),
            format!("{URL}{SETUP_NEW_PATH}")
        )]
    );
    assert_eq!(SETUP_NEW_PATH, "/setup?path=new");
}

#[tokio::test]
async fn the_start_choice_on_a_set_up_wrapt_opens_it_plainly_and_brings_back_a_removed_entry() {
    let r = local_rig();
    let id = r.entry();
    r.shell.remove_instance(&id).await.unwrap();
    r.fake.set_state(State::Stopped);
    r.fake.script(Script::Ready(URL));
    r.shell.start_local_server().await.unwrap();
    let entries = r.local_entries();
    assert_eq!(entries.len(), 1, "the person asked for it");
    assert_eq!(
        r.host.shown(),
        vec![(window_label(&entries[0].id), format!("{URL}/"))],
        "no setup path for a Wrapt that was set up"
    );
}

#[tokio::test]
async fn the_start_choice_brings_back_the_entry_when_the_server_kept_running() {
    let r = local_rig();
    let id = r.entry();
    // "Remove from list" leaves the server running: it stays Ready and fires no new `ready`.
    r.shell.remove_instance(&id).await.unwrap();
    assert!(r.local_entries().is_empty());
    assert!(r.stored().unwrap().entry_created);
    assert!(matches!(r.fake.state(), State::Ready { .. }));
    r.shell.start_local_server().await.unwrap();
    let entries = r.local_entries();
    assert_eq!(
        entries.len(),
        1,
        "the entry is created from the running origin"
    );
    assert_eq!(
        r.host.shown(),
        vec![(window_label(&entries[0].id), format!("{URL}/"))],
        "opened, and not at the setup path"
    );
}

#[tokio::test]
async fn a_start_that_fails_shows_the_failed_page_and_keeps_the_record() {
    let r = local_rig();
    r.fake.script(Script::Fail(failed("postgres_missing")));
    r.shell.start_local_server().await.unwrap();
    assert_eq!(r.host.pages(), vec![Page::Starting, Page::ServerFailed]);
    assert!(r.host.shown().is_empty());
    assert!(r.stored().is_some());
    assert!(r.shell.instances().is_empty());
}

#[tokio::test]
async fn the_start_choice_is_refused_where_no_local_server_can_run() {
    let r = local_rig();
    r.fake.set_available(false);
    assert_eq!(
        r.shell.start_local_server().await,
        Err(ShellError::LocalUnavailable)
    );
    assert!(r.stored().is_none());
    assert!(r.host.pages().is_empty());
    assert_eq!(r.fake.retries(), 0);
}

#[tokio::test]
async fn try_again_starts_it_afresh_and_opens_it_when_ready() {
    let r = local_rig();
    r.record(false);
    r.fake.set_state(failed("server_failed"));
    r.fake.script(Script::Ready(URL));
    // The fake only turns a stopped state into a start: reset it as the real supervisor does.
    r.fake.set_state(State::Stopped);
    r.shell.retry_local_server().await.unwrap();
    assert_eq!(r.fake.retries(), 1);
    assert_eq!(r.host.pages(), vec![Page::Starting]);
    assert_eq!(
        r.host.shown()[0].1,
        format!("{URL}{SETUP_NEW_PATH}"),
        "the first start never finished, so it is still a new setup"
    );
}

// --- the supporting commands ---

#[tokio::test]
async fn the_view_carries_the_state_the_computer_and_whether_it_can_run() {
    let r = local_rig();
    r.record(false);
    r.fake.set_state(State::Ready { url: URL.into() });
    let view = serde_json::to_value(r.shell.local_view()).unwrap();
    assert_eq!(view["state"], "ready");
    assert_eq!(view["url"], URL);
    assert_eq!(view["available"], true);
    assert_eq!(view["has_record"], true);
    assert_eq!(
        view["computer"],
        if cfg!(target_os = "macos") {
            "mac"
        } else {
            "linux"
        }
    );

    r.fake.set_state(State::Failed {
        code: "port_in_use".into(),
        message: "m".into(),
        port: Some(7300),
        found: None,
    });
    let view = serde_json::to_value(r.shell.local_view()).unwrap();
    assert_eq!(view["state"], "failed");
    assert_eq!(view["code"], "port_in_use");
    assert_eq!(view["port"], 7300);
}

#[tokio::test]
async fn the_picker_list_marks_the_local_entry() {
    let r = local_rig();
    r.entry();
    r.shell
        .add_instance("Work", "https://work.example")
        .await
        .unwrap();
    let list = r.shell.list_instances();
    assert_eq!(list.iter().filter(|i| i.local).count(), 1);
    assert!(list.iter().find(|i| i.local).unwrap().name == local_name());
}

#[tokio::test]
async fn the_log_folder_opens_in_the_file_manager() {
    let r = local_rig();
    r.record(false);
    std::fs::remove_dir_all(r.home().join("logs")).unwrap();
    r.shell.local_server_open(LocalOpen::Logs).unwrap();
    assert_eq!(r.host.folders(), vec![r.home().join("logs")]);
    assert!(r.home().join("logs").is_dir(), "created when missing");
}

#[tokio::test]
async fn the_postgres_link_opens_in_the_system_browser() {
    let r = local_rig();
    r.shell
        .local_server_open(LocalOpen::PostgresDownload)
        .unwrap();
    let want = if cfg!(target_os = "macos") {
        POSTGRES_DOWNLOAD_MAC
    } else {
        POSTGRES_DOWNLOAD_LINUX
    };
    assert_eq!(r.host.external(), vec![want.to_owned()]);
    assert_eq!(
        POSTGRES_DOWNLOAD_MAC,
        "https://postgresapp.com/downloads.html"
    );
    assert_eq!(
        POSTGRES_DOWNLOAD_LINUX,
        "https://www.postgresql.org/download/linux/"
    );
}

#[tokio::test]
async fn open_it_opens_the_local_address_in_the_system_browser() {
    let r = local_rig();
    r.entry();
    r.shell.local_server_open(LocalOpen::InBrowser).unwrap();
    assert_eq!(r.host.external(), vec![format!("{URL}/")]);
}

#[tokio::test]
async fn open_it_falls_back_to_the_persisted_port_and_otherwise_refuses() {
    let r = local_rig();
    r.record(false);
    assert!(r.shell.local_server_open(LocalOpen::InBrowser).is_err());
    std::fs::write(
        r.home().join("ports.json"),
        r#"{"app":7311,"blob":7312,"sandbox":7313,"hooks":7314,"postgres":7315}"#,
    )
    .unwrap();
    r.shell.local_server_open(LocalOpen::InBrowser).unwrap();
    assert_eq!(r.host.external(), vec!["http://127.0.0.1:7311/".to_owned()]);
}
