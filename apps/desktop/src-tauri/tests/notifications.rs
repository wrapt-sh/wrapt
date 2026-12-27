//! The notification path end to end with fakes: the real shell and supervisor, driven through
//! add, sign-in, a notice and removal. No network, no keychain, no GUI.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::mpsc;
use url::Url;
use wrapt_desktop_lib::api::{ApiError, InstanceApi, TokenGrant};
use wrapt_desktop_lib::backoff::Random;
use wrapt_desktop_lib::click::PendingClick;
use wrapt_desktop_lib::feed::{
    Connector, Event, Feed, FeedError, Frame, Handshake, Inbox, InboxCounts, InboxError, InboxItem,
    InboxPage, ItemState,
};
use wrapt_desktop_lib::instances::{Instance, InstanceStore};
use wrapt_desktop_lib::notified::NotifiedStore;
use wrapt_desktop_lib::notify::{BadgeSink, BadgeTotal, Notifier};
use wrapt_desktop_lib::notifytext::Text;
use wrapt_desktop_lib::origin::Origin;
use wrapt_desktop_lib::pages::Page;
use wrapt_desktop_lib::pkce::Secret;
use wrapt_desktop_lib::shell::{Host, HostError, Shell};
use wrapt_desktop_lib::supervisor::Supervisor;
use wrapt_desktop_lib::tokens::{MemoryTokenStore, TokenStore as _};
use wrapt_desktop_lib::version::VersionInfo;
use wrapt_desktop_lib::watcher::{Clock, Deps, InboxFactory};

// ---- fakes

struct FakeApi;
impl InstanceApi for FakeApi {
    async fn fetch_version(&self, _: &Origin) -> Result<VersionInfo, ApiError> {
        Ok(VersionInfo {
            server_version: "1.0.0".to_owned(),
            min_desktop_version: "0".to_owned(),
            desktop_callbacks: Vec::new(),
        })
    }
    async fn fetch_options(
        &self,
        _: &Origin,
    ) -> Result<wrapt_desktop_lib::api::AuthOptions, ApiError> {
        Ok(wrapt_desktop_lib::api::AuthOptions::default())
    }
    async fn revoke_current(&self, _: &Origin, _: &Secret) -> Result<(), ApiError> {
        Ok(())
    }
    async fn exchange_code(
        &self,
        _: &Origin,
        _: &Secret,
        _: &Secret,
        _: &str,
    ) -> Result<TokenGrant, ApiError> {
        Ok(serde_json::from_value(serde_json::json!({
            "ticket": "TICKET", "access_token": "pat-1", "token_expires_in": 3600
        }))
        .unwrap())
    }
}

#[derive(Clone, Default)]
struct FakeHost(Arc<Mutex<Vec<String>>>);
impl Host for FakeHost {
    fn show_instance(
        &self,
        _: &Instance,
        _: &Url,
        _: wrapt_desktop_lib::shell::Show<'_>,
    ) -> Result<bool, wrapt_desktop_lib::shell::HostError> {
        Ok(true)
    }
    fn load_instance_hidden(
        &self,
        _: &Instance,
        _: &Url,
        _: &dyn Fn() -> bool,
    ) -> Result<bool, wrapt_desktop_lib::shell::HostError> {
        Ok(false)
    }
    fn close_instance(&self, _: &str) {}
    fn show_page_if(&self, _: &Page, _: &dyn Fn() -> bool) -> bool {
        true
    }
    fn current_wrapt(&self) -> Option<String> {
        None
    }
    fn show_current(&self, _: &dyn Fn() -> bool) -> bool {
        false
    }
    fn eval(&self, _: &str, _: String) -> Result<(), HostError> {
        Ok(())
    }
    fn load_count(&self, _: &str) -> u64 {
        0
    }
    fn open_external(&self, url: &Url) -> Result<(), HostError> {
        self.0.lock().unwrap().push(url.as_str().to_owned());
        Ok(())
    }
    fn open_folder(&self, _: &std::path::Path) -> Result<(), HostError> {
        Ok(())
    }
    fn instances_changed(&self, _: &[Instance]) {}
    async fn clear_web_data(&self, _: &str) -> Result<(), HostError> {
        Ok(())
    }
}

struct Zero;
impl Random for Zero {
    fn next_unit(&mut self) -> f64 {
        0.5
    }
}
impl Default for Zero {
    fn default() -> Self {
        Self
    }
}

struct Conn(mpsc::UnboundedReceiver<Event>);
impl Feed for Conn {
    async fn send_text(&mut self, _: String) -> Result<(), FeedError> {
        Ok(())
    }
    async fn next(&mut self) -> Event {
        match self.0.recv().await {
            Some(e) => e,
            None => std::future::pending().await,
        }
    }
}

#[derive(Clone, Default)]
struct Socket {
    queue: Arc<Mutex<VecDeque<mpsc::UnboundedReceiver<Event>>>>,
    connects: Arc<Mutex<u32>>,
}
impl Connector for Socket {
    type Conn = Conn;
    async fn connect(&self, _: &Handshake) -> Result<Conn, FeedError> {
        *self.connects.lock().unwrap() += 1;
        self.queue
            .lock()
            .unwrap()
            .pop_front()
            .map(Conn)
            .ok_or(FeedError::Connect)
    }
}

#[derive(Clone, Default)]
struct FakeInbox(Arc<Mutex<Vec<InboxItem>>>);
impl Inbox for FakeInbox {
    async fn list(&self, _: Option<&str>) -> Result<InboxPage, InboxError> {
        Ok(InboxPage {
            items: self.0.lock().unwrap().clone(),
            next_cursor: None,
        })
    }
    async fn notification_title(&self, _: &str) -> Result<String, InboxError> {
        Ok("Fix the login page".to_owned())
    }
    async fn counts(&self) -> Result<InboxCounts, InboxError> {
        let items = self.0.lock().unwrap();
        Ok(InboxCounts {
            all: items.len() as i64,
            unread: items.len() as i64,
        })
    }
}
struct Factory(FakeInbox);
impl InboxFactory for Factory {
    type Inbox = FakeInbox;
    fn make(&self, _: &Origin, _: &Secret) -> Result<FakeInbox, InboxError> {
        Ok(self.0.clone())
    }
}

#[derive(Clone, Default)]
struct Notes {
    shown: Arc<Mutex<Vec<(Text, PendingClick)>>>,
    forgotten: Arc<Mutex<Vec<String>>>,
}
impl Notifier for Notes {
    fn notify(&self, _: &str, text: &Text, click: PendingClick) {
        self.shown.lock().unwrap().push((text.clone(), click));
    }
    fn forget_instance(&self, id: &str) {
        self.forgotten.lock().unwrap().push(id.to_owned());
    }
}

#[derive(Default)]
struct Sink(Mutex<Vec<Option<i64>>>);
impl BadgeSink for Sink {
    fn set(&self, value: Option<i64>) {
        self.0.lock().unwrap().push(value);
    }
}

struct Clk;
impl Clock for Clk {
    fn now_micros(&self) -> i64 {
        1_800_000_000_000_000
    }
}

fn item(id: &str, minute: u32) -> InboxItem {
    InboxItem {
        id: id.to_owned(),
        state: ItemState::Open,
        seen_at: None,
        overflow: false,
        subject_ref: Some("T-7".to_owned()),
        created_at: format!("2026-11-20T10:{minute:02}:00.000Z"),
        group_key: None,
    }
}

fn query(url: &str, key: &str) -> String {
    Url::parse(url)
        .unwrap()
        .query_pairs()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.into_owned())
        .unwrap()
}

async fn settle() {
    tokio::time::sleep(Duration::from_millis(5)).await;
}

#[tokio::test(start_paused = true)]
async fn add_sign_in_notice_and_remove_drive_the_watcher_and_the_badge() {
    let dir = tempfile::tempdir().unwrap();
    let tokens = Arc::new(MemoryTokenStore::new());
    let socket = Socket::default();
    let (tx, rx) = mpsc::unbounded_channel();
    socket.queue.lock().unwrap().push_back(rx);
    let inbox = FakeInbox::default();
    *inbox.0.lock().unwrap() = vec![item("old-1", 1), item("old-2", 2)];
    let notes = Notes::default();
    let sink = Arc::new(Sink::default());
    let notified_dir = dir.path().join("notified");

    let deps = Arc::new(Deps {
        connector: socket.clone(),
        inboxes: Factory(inbox.clone()),
        tokens: Arc::clone(&tokens),
        notifier: notes.clone(),
        badges: BadgeTotal::new(Arc::clone(&sink)),
        clock: Clk,
        store: NotifiedStore::new(notified_dir.clone()),
        client: "test".to_owned(),
    });
    let supervisor: Arc<Supervisor<_, _, _, _, _, _, Zero>> = Supervisor::new(Arc::clone(&deps));

    let host = FakeHost::default();
    let shell = Shell::new(
        FakeApi,
        Arc::clone(&tokens),
        host.clone(),
        InstanceStore::open(dir.path().join("instances.json")).unwrap(),
        dir.path().to_path_buf(),
        "0.1.0",
        Box::new(|| 1000),
    );
    let for_changes = Arc::clone(&supervisor);
    shell.set_observer(Box::new(move |list| for_changes.sync(list)));

    // Add: no token yet, so no watcher.
    let added = shell
        .add_instance("Work", "https://work.example")
        .await
        .unwrap();
    settle().await;
    assert_eq!(*socket.connects.lock().unwrap(), 0);

    // Sign in: the token lands, the watcher starts, the badge shows the unread count.
    shell.open_instance(&added.id, None).await.unwrap();
    let authorize = host.0.lock().unwrap().pop().unwrap();
    let state = query(&authorize, "state");
    shell
        .handle_deep_link(&format!("workplace://auth?code=CODE&state={state}"))
        .await;
    settle().await;
    assert_eq!(*socket.connects.lock().unwrap(), 1);
    assert_eq!(sink.0.lock().unwrap().last(), Some(&Some(2)));
    assert!(notes.shown.lock().unwrap().is_empty(), "no backlog flood");

    // A notice with a new item: one notification (the server's title, a generic body) that opens the item, and the badge grows.
    inbox.0.lock().unwrap().insert(0, item("new", 9));
    tx.send(Event::Frame(Frame::Notify {
        kind: "inbox.item.created".to_owned(),
    }))
    .unwrap();
    settle().await;
    {
        let shown = notes.shown.lock().unwrap();
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].0.title, "Fix the login page", "the server's title");
        assert_eq!(shown[0].0.body, "New activity in Wrapt");
        assert_eq!(shown[0].1.instance_id, added.id);
        assert_eq!(shown[0].1.subject_ref.as_deref(), Some("T-7"));
    }
    assert_eq!(sink.0.lock().unwrap().last(), Some(&Some(3)));
    assert!(notified_dir.join(format!("{}.json", added.id)).exists());

    // Sign out: the watcher stops and the badge share clears; the instance stays listed.
    shell.sign_out(&added.id).await.unwrap();
    settle().await;
    assert_eq!(supervisor.active(), 0, "the watcher stopped");
    assert_eq!(
        sink.0.lock().unwrap().last(),
        Some(&None),
        "the badge share cleared"
    );
    assert!(tokens.get(&added.id).unwrap().is_none());
    assert_eq!(shell.instances().len(), 1);

    // Remove: the watcher stops, the badge falls, the notified file and pending clicks go.
    shell.remove_instance(&added.id).await.unwrap();
    settle().await;
    assert_eq!(sink.0.lock().unwrap().last(), Some(&None));
    assert!(!notified_dir.join(format!("{}.json", added.id)).exists());
    assert_eq!(*notes.forgotten.lock().unwrap(), vec![added.id.clone()]);
    let _ = tx.send(Event::Frame(Frame::Notify {
        kind: "inbox.item.created".to_owned(),
    }));
    tokio::time::sleep(Duration::from_secs(120)).await;
    assert_eq!(notes.shown.lock().unwrap().len(), 1);
    assert_eq!(supervisor.active(), 0);
}
