//! The per-instance notification task (OS3i). No Tauri types: the socket,
//! the Inbox, the keychain, the OS notification, the badge and the clock are all seams.
//!
//! One task per signed-in instance: connect with the bearer, subscribe to `user:me`, reconcile on
//! connect, on every `inbox.*` notice, on `resync`, on a 60 s counts timer and on a retry after a
//! failed read. The high-water mark and the notified set are persisted only after a pass
//! succeeded.

use std::time::Duration;

use tokio::sync::watch;
use tokio::time::Instant;

use crate::backoff::{Backoff, CloseAction, Random, classify_close};
use crate::click::PendingClick;
use crate::feed::{
    self, Connector, Event, Feed, FeedError, Frame, Inbox, InboxCounts, InboxError, ping_frame,
};
use crate::instances::Instance;
use crate::notified::{NotifiedState, NotifiedStore};
use crate::notify::{BadgeShare, Notifier};
use crate::notifytext::{TitlePolicy, compose};
use crate::origin::Origin;
use crate::pkce::Secret;
use crate::reconcile::{Alert, list_new, needs_list, reconcile};
use crate::tokens::TokenStore;

/// How often the cheap counts read runs while connected.
pub const POLL: Duration = Duration::from_secs(60);
/// The application-level keep-alive.
pub const PING: Duration = Duration::from_secs(30);
/// How long a single alert waits for the server's notification title before it shows the
/// generic one.
pub const TITLE_TIMEOUT: Duration = Duration::from_secs(3);

/// Wall-clock time, injected.
pub trait Clock: Send + Sync {
    fn now_micros(&self) -> i64;
}

/// The real clock.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    // The desktop shell is outside the server's Ctx/Clock design (ADR-0001); this is the one
    // wall-clock read of the notification task.
    #[allow(clippy::disallowed_methods)]
    fn now_micros(&self) -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
            .and_then(|d| i64::try_from(d.as_micros()).ok())
            .unwrap_or(0)
    }
}

/// Makes the Inbox reader of one instance for one token.
pub trait InboxFactory: Send + Sync {
    type Inbox: Inbox;
    /// # Errors
    /// [`InboxError`] when the reader cannot be built.
    fn make(&self, origin: &Origin, token: &Secret) -> Result<Self::Inbox, InboxError>;
}

/// The real factory.
#[derive(Debug, Default, Clone, Copy)]
pub struct ReqwestInboxFactory;

impl InboxFactory for ReqwestInboxFactory {
    type Inbox = feed::ReqwestInbox;
    fn make(&self, origin: &Origin, token: &Secret) -> Result<Self::Inbox, InboxError> {
        feed::ReqwestInbox::new(origin.clone(), Secret::new(token.expose().to_owned()))
    }
}

/// Everything a watcher talks to.
pub struct Deps<C, F, T, N, B, K> {
    pub connector: C,
    pub inboxes: F,
    pub tokens: T,
    pub notifier: N,
    pub badges: B,
    pub clock: K,
    pub store: NotifiedStore,
    /// The `hello` client name.
    pub client: String,
}

/// Why a watcher ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    /// Asked to stop (removal, token replaced, shutdown); the caller cleans up.
    Cancelled,
    /// Close 4401, or the instance refused the token on a read: the token is no good.
    Unauthorized,
    /// There is no token (any more).
    TokenGone,
    /// The stored token is not the one this watcher started with.
    TokenChanged,
}

/// Asks a watcher to stop. Dropping it stops the watcher too.
#[derive(Debug)]
pub struct CancelHandle(watch::Sender<bool>);

/// The watcher's side of [`CancelHandle`].
#[derive(Debug, Clone)]
pub struct CancelToken(watch::Receiver<bool>);

#[must_use]
pub fn cancel_pair() -> (CancelHandle, CancelToken) {
    let (tx, rx) = watch::channel(false);
    (CancelHandle(tx), CancelToken(rx))
}

impl CancelHandle {
    pub fn cancel(&self) {
        let _ = self.0.send(true);
    }
}

impl CancelToken {
    /// Resolves when cancelled (or when the handle is gone). Cancel-safe.
    pub async fn cancelled(&mut self) {
        let _ = self.0.wait_for(|stop| *stop).await;
    }
}

/// Sleeps `delay`; `false` when cancelled first.
async fn sleep_or_cancel(cancel: &mut CancelToken, delay: Duration) -> bool {
    tokio::select! {
        biased;
        () = cancel.cancelled() => false,
        () = tokio::time::sleep(delay) => true,
    }
}

/// The server's title for one item, `None` on any failure or after [`TITLE_TIMEOUT`].
async fn server_title<I: Inbox>(inbox: &I, item_id: &str) -> Option<String> {
    tokio::time::timeout(TITLE_TIMEOUT, inbox.notification_title(item_id))
        .await
        .ok()?
        .ok()
}

enum SessionEnd {
    Stop(Exit),
    /// The socket ended (or the server asked for a reconnect); reconnect with the backoff.
    Dropped,
}

struct Task<'a, C, F, T, N, B, K, R> {
    deps: &'a Deps<C, F, T, N, B, K>,
    instance: &'a Instance,
    state: NotifiedState,
    last_counts: Option<InboxCounts>,
    /// Reconnect delays.
    backoff: Backoff,
    /// Delays of the retry after a failed read, independent of the socket.
    retry_backoff: Backoff,
    rng: R,
}

/// Runs the watcher of one instance until it must stop.
pub async fn run<C, F, T, N, B, K, R>(
    deps: &Deps<C, F, T, N, B, K>,
    instance: &Instance,
    mut cancel: CancelToken,
    rng: R,
) -> Exit
where
    C: Connector,
    F: InboxFactory,
    T: TokenStore,
    N: Notifier,
    B: BadgeShare,
    K: Clock,
    R: Random + Send,
{
    // A keychain error is not a missing token: retry with the backoff until it answers (or the
    // watcher is cancelled). Only an answered "no token" ends the watcher.
    let mut rng = rng;
    let mut read_backoff = Backoff::new();
    let started = loop {
        match deps.tokens.get(&instance.id) {
            Ok(Some(token)) => break token.expose().to_owned(),
            Ok(None) => {
                deps.badges.clear(&instance.id);
                return Exit::TokenGone;
            }
            Err(_) => {
                let delay = read_backoff.next_delay(&mut rng);
                if !sleep_or_cancel(&mut cancel, delay).await {
                    return Exit::Cancelled;
                }
            }
        }
    };
    let mut task = Task {
        deps,
        instance,
        state: deps.store.load(&instance.id).state,
        last_counts: None,
        backoff: Backoff::new(),
        retry_backoff: Backoff::new(),
        rng,
    };
    let exit = task.connect_loop(&mut cancel, &started).await;
    if exit != Exit::Cancelled {
        // The count of an instance that cannot be read any more must not stay in the badge.
        deps.badges.clear(&instance.id);
    }
    exit
}

impl<C, F, T, N, B, K, R> Task<'_, C, F, T, N, B, K, R>
where
    C: Connector,
    F: InboxFactory,
    T: TokenStore,
    N: Notifier,
    B: BadgeShare,
    K: Clock,
    R: Random + Send,
{
    async fn connect_loop(&mut self, cancel: &mut CancelToken, started: &str) -> Exit {
        loop {
            let token = match self.deps.tokens.get(&self.instance.id) {
                Ok(Some(t)) if t.expose() == started => Some(t),
                Ok(Some(_)) => return Exit::TokenChanged,
                Ok(None) => return Exit::TokenGone,
                // A keychain hiccup: try again later.
                Err(_) => None,
            };
            let connected = match token {
                Some(token) => self.try_connect(cancel, &token).await,
                None => Err(None),
            };
            match connected {
                Ok((mut conn, inbox)) => {
                    let since = Instant::now();
                    let end = self.session(cancel, &mut conn, &inbox).await;
                    self.backoff.connection_ended(since.elapsed());
                    if let SessionEnd::Stop(exit) = end {
                        return exit;
                    }
                }
                Err(Some(exit)) => return exit,
                Err(None) => {}
            }
            let delay = self.backoff.next_delay(&mut self.rng);
            if !sleep_or_cancel(cancel, delay).await {
                return Exit::Cancelled;
            }
        }
    }

    /// `Err(Some(exit))` stops the watcher, `Err(None)` retries.
    async fn try_connect(
        &mut self,
        cancel: &mut CancelToken,
        token: &Secret,
    ) -> Result<(C::Conn, F::Inbox), Option<Exit>> {
        let Ok(inbox) = self.deps.inboxes.make(&self.instance.origin, token) else {
            return Err(None);
        };
        let opened = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(Some(Exit::Cancelled)),
            r = feed::open(&self.deps.connector, &self.instance.origin, token, &self.deps.client) => r,
        };
        match opened {
            Ok(conn) => Ok((conn, inbox)),
            Err(FeedError::Unauthorized) => Err(Some(Exit::Unauthorized)),
            Err(_) => Err(None),
        }
    }

    async fn session(
        &mut self,
        cancel: &mut CancelToken,
        conn: &mut C::Conn,
        inbox: &F::Inbox,
    ) -> SessionEnd {
        self.last_counts = None;
        let mut retry_at: Option<Instant> = None;
        let mut next_poll = Instant::now() + POLL;
        let mut next_ping = Instant::now() + PING;
        if let Some(exit) = self.attempt(cancel, inbox, true, &mut retry_at).await {
            return SessionEnd::Stop(exit);
        }
        loop {
            let retry = async {
                match retry_at {
                    Some(at) => tokio::time::sleep_until(at).await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                biased;
                () = cancel.cancelled() => return SessionEnd::Stop(Exit::Cancelled),
                event = conn.next() => match event {
                    Event::Closed(code) => {
                        return match classify_close(code) {
                            CloseAction::Stop => SessionEnd::Stop(Exit::Unauthorized),
                            CloseAction::Retry => SessionEnd::Dropped,
                        };
                    }
                    Event::Frame(Frame::Notify { .. } | Frame::Resync) => {
                        if let Some(exit) = self.attempt(cancel, inbox, true, &mut retry_at).await {
                            return SessionEnd::Stop(exit);
                        }
                    }
                    Event::Frame(Frame::Reconnect { after_ms }) => {
                        self.backoff.server_delay(after_ms);
                        return SessionEnd::Dropped;
                    }
                    Event::Frame(_) => {}
                },
                () = retry => {
                    retry_at = None;
                    if let Some(exit) = self.attempt(cancel, inbox, true, &mut retry_at).await {
                        return SessionEnd::Stop(exit);
                    }
                }
                () = tokio::time::sleep_until(next_poll) => {
                    next_poll = Instant::now() + POLL;
                    if let Some(exit) = self.attempt(cancel, inbox, false, &mut retry_at).await {
                        return SessionEnd::Stop(exit);
                    }
                }
                () = tokio::time::sleep_until(next_ping) => {
                    next_ping = Instant::now() + PING;
                    if conn.send_text(ping_frame()).await.is_err() {
                        return SessionEnd::Dropped;
                    }
                }
            }
        }
    }

    /// One pass; a failure schedules a retry, an unusable token stops the watcher.
    async fn attempt(
        &mut self,
        cancel: &mut CancelToken,
        inbox: &F::Inbox,
        full: bool,
        retry_at: &mut Option<Instant>,
    ) -> Option<Exit> {
        let result = tokio::select! {
            biased;
            () = cancel.cancelled() => return Some(Exit::Cancelled),
            r = self.pass(inbox, full) => r,
        };
        match result {
            // Only a pass that read the list answers a failed list: a counts-only pass says
            // nothing about the items, so a pending retry stays.
            Ok(listed) => {
                if listed {
                    self.retry_backoff.reset();
                    *retry_at = None;
                }
                None
            }
            Err(InboxError::Unauthorized) => Some(Exit::Unauthorized),
            Err(_) => {
                let delay = self.retry_backoff.next_delay(&mut self.rng);
                *retry_at = Some(Instant::now() + delay);
                None
            }
        }
    }

    /// `Ok(true)` when the list was read and reconciled, `Ok(false)` for a counts-only pass.
    async fn pass(&mut self, inbox: &F::Inbox, full: bool) -> Result<bool, InboxError> {
        let id = self.instance.id.as_str();
        let counts = inbox.counts().await?;
        if !full && !needs_list(self.last_counts, counts) {
            self.last_counts = Some(counts);
            self.deps
                .badges
                .set(id, u32::try_from(counts.unread.max(0)).unwrap_or(u32::MAX));
            return Ok(false);
        }
        let items = list_new(inbox).await?;
        let now = self.deps.clock.now_micros();
        let decision = reconcile(&items, counts, &self.state, now);
        // The pass succeeded: from here nothing fails, so the state moves with the notifications.
        // The titles are asked first (the only awaits after the list was read), so a stop cannot
        // land between two notifications and the recorded state; any failure is the generic title.
        let mut titles = Vec::with_capacity(decision.alerts.len());
        for alert in &decision.alerts {
            titles.push(match alert {
                Alert::Item(item) => server_title(inbox, &item.id).await,
                Alert::Batch { .. } => None,
            });
        }
        for (alert, title) in decision.alerts.iter().zip(titles) {
            let text = compose(TitlePolicy::FromServer, id, alert, title.as_deref());
            let subject_ref = match alert {
                Alert::Item(item) => item.subject_ref.clone(),
                Alert::Batch { .. } => None,
            };
            let click = PendingClick {
                instance_id: id.to_owned(),
                subject_ref,
                at_secs: u64::try_from(now / 1_000_000).unwrap_or(0),
            };
            self.deps.notifier.notify(id, &text, click);
        }
        for recorded in &decision.record {
            self.state.insert(recorded);
        }
        if let Some(mark) = decision.new_high_water {
            self.state.set_high_water(mark);
        }
        // Best effort: a failed write only means a repeat after a restart.
        let _ = self.deps.store.save(id, &self.state);
        self.last_counts = Some(counts);
        self.deps.badges.set(id, decision.badge);
        Ok(true)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::feed::{Handshake, InboxItem, InboxPage, ItemState};
    use crate::notifytext::Text;
    use crate::tokens::MemoryTokenStore;
    use std::collections::{HashMap, VecDeque};
    use std::sync::atomic::{AtomicI64, AtomicU32, Ordering};
    use std::sync::{Arc, Mutex};
    use tokio::sync::mpsc;

    const ID: &str = "0190a1b2-0000-4000-8000-000000000001";

    // ---- fakes

    struct ZeroRandom;
    impl Random for ZeroRandom {
        fn next_unit(&mut self) -> f64 {
            0.999_999
        }
    }

    #[derive(Default)]
    struct SocketState {
        queue: Mutex<VecDeque<Result<FakeConn, FeedError>>>,
        connects: AtomicU32,
        bearers: Mutex<Vec<String>>,
        sent: Arc<Mutex<Vec<String>>>,
    }

    #[derive(Clone, Default)]
    struct FakeConnector(Arc<SocketState>);

    struct FakeConn {
        rx: mpsc::UnboundedReceiver<Event>,
        sent: Arc<Mutex<Vec<String>>>,
    }

    impl Feed for FakeConn {
        async fn send_text(&mut self, text: String) -> Result<(), FeedError> {
            self.sent.lock().unwrap().push(text);
            Ok(())
        }
        async fn next(&mut self) -> Event {
            // A dropped test sender leaves the socket silent, like a quiet server.
            match self.rx.recv().await {
                Some(e) => e,
                None => std::future::pending().await,
            }
        }
    }

    impl Connector for FakeConnector {
        type Conn = FakeConn;
        async fn connect(&self, handshake: &Handshake) -> Result<FakeConn, FeedError> {
            self.0.connects.fetch_add(1, Ordering::SeqCst);
            self.0
                .bearers
                .lock()
                .unwrap()
                .push(handshake.authorization());
            self.0
                .queue
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or(Err(FeedError::Connect))
        }
    }

    impl FakeConnector {
        /// Queues a connection and returns the sender that drives it.
        fn add(&self) -> mpsc::UnboundedSender<Event> {
            let (tx, rx) = mpsc::unbounded_channel();
            self.0.queue.lock().unwrap().push_back(Ok(FakeConn {
                rx,
                sent: Arc::clone(&self.0.sent),
            }));
            tx
        }
        fn connects(&self) -> u32 {
            self.0.connects.load(Ordering::SeqCst)
        }
        fn sent(&self) -> Vec<String> {
            self.0.sent.lock().unwrap().clone()
        }
    }

    #[derive(Default)]
    struct InboxState {
        items: Mutex<Vec<InboxItem>>,
        counts: Mutex<Option<InboxCounts>>,
        fail_list: AtomicU32,
        fail_counts: AtomicU32,
        unauthorized: Mutex<bool>,
        list_calls: AtomicU32,
        counts_calls: AtomicU32,
        /// Item id to the title the server would give; an item without one answers 404.
        titles: Mutex<HashMap<String, String>>,
        title_calls: Mutex<Vec<String>>,
        /// The title read never answers.
        hang_titles: std::sync::atomic::AtomicBool,
    }

    #[derive(Clone, Default)]
    struct FakeInbox(Arc<InboxState>);

    impl Inbox for FakeInbox {
        async fn list(&self, _cursor: Option<&str>) -> Result<InboxPage, InboxError> {
            self.0.list_calls.fetch_add(1, Ordering::SeqCst);
            if *self.0.unauthorized.lock().unwrap() {
                return Err(InboxError::Unauthorized);
            }
            if self
                .0
                .fail_list
                .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
                .is_ok()
            {
                return Err(InboxError::Unavailable);
            }
            Ok(InboxPage {
                items: self.0.items.lock().unwrap().clone(),
                next_cursor: None,
            })
        }
        async fn notification_title(&self, id: &str) -> Result<String, InboxError> {
            self.0.title_calls.lock().unwrap().push(id.to_owned());
            if self.0.hang_titles.load(Ordering::SeqCst) {
                std::future::pending::<()>().await;
            }
            self.0
                .titles
                .lock()
                .unwrap()
                .get(id)
                .cloned()
                .ok_or(InboxError::Unavailable)
        }
        async fn counts(&self) -> Result<InboxCounts, InboxError> {
            self.0.counts_calls.fetch_add(1, Ordering::SeqCst);
            if *self.0.unauthorized.lock().unwrap() {
                return Err(InboxError::Unauthorized);
            }
            if self
                .0
                .fail_counts
                .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
                .is_ok()
            {
                return Err(InboxError::Unavailable);
            }
            let explicit = *self.0.counts.lock().unwrap();
            Ok(explicit.unwrap_or_else(|| {
                let items = self.0.items.lock().unwrap();
                let unread = items.iter().filter(|i| i.seen_at.is_none()).count();
                InboxCounts {
                    all: i64::try_from(items.len()).unwrap(),
                    unread: i64::try_from(unread).unwrap(),
                }
            }))
        }
    }

    impl FakeInbox {
        fn set_title(&self, id: &str, title: &str) {
            self.0
                .titles
                .lock()
                .unwrap()
                .insert(id.to_owned(), title.to_owned());
        }
        fn title_calls(&self) -> Vec<String> {
            self.0.title_calls.lock().unwrap().clone()
        }
        fn set(&self, items: Vec<InboxItem>) {
            *self.0.items.lock().unwrap() = items;
        }
        fn set_counts(&self, all: i64, unread: i64) {
            *self.0.counts.lock().unwrap() = Some(InboxCounts { all, unread });
        }
        fn lists(&self) -> u32 {
            self.0.list_calls.load(Ordering::SeqCst)
        }
    }

    /// The default inbox, and others by origin text.
    struct FakeFactory(FakeInbox, Mutex<HashMap<String, FakeInbox>>);
    impl InboxFactory for FakeFactory {
        type Inbox = FakeInbox;
        fn make(&self, origin: &Origin, _: &Secret) -> Result<FakeInbox, InboxError> {
            Ok(self
                .1
                .lock()
                .unwrap()
                .get(origin.as_str())
                .cloned()
                .unwrap_or_else(|| self.0.clone()))
        }
    }

    #[derive(Clone, Default)]
    struct FakeNotifier(
        Arc<Mutex<Vec<(String, Text, PendingClick)>>>,
        Arc<Mutex<Vec<String>>>,
    );
    impl Notifier for FakeNotifier {
        fn notify(&self, instance_id: &str, text: &Text, click: PendingClick) {
            self.0
                .lock()
                .unwrap()
                .push((instance_id.to_owned(), text.clone(), click));
        }
        fn forget_instance(&self, id: &str) {
            self.1.lock().unwrap().push(id.to_owned());
        }
    }
    impl FakeNotifier {
        fn count(&self) -> usize {
            self.0.lock().unwrap().len()
        }
    }

    #[derive(Clone, Default)]
    struct FakeBadges(Arc<Mutex<HashMap<String, u32>>>);
    impl BadgeShare for FakeBadges {
        fn set(&self, id: &str, unread: u32) {
            self.0.lock().unwrap().insert(id.to_owned(), unread);
        }
        fn clear(&self, id: &str) {
            self.0.lock().unwrap().remove(id);
        }
    }
    impl FakeBadges {
        fn get(&self) -> Option<u32> {
            self.0.lock().unwrap().get(ID).copied()
        }
    }

    struct FixedClock(Arc<AtomicI64>);
    impl Clock for FixedClock {
        fn now_micros(&self) -> i64 {
            self.0.load(Ordering::SeqCst)
        }
    }

    type TestDeps = Deps<
        FakeConnector,
        FakeFactory,
        Arc<MemoryTokenStore>,
        FakeNotifier,
        FakeBadges,
        FixedClock,
    >;

    struct Rig {
        deps: Arc<TestDeps>,
        socket: FakeConnector,
        inbox: FakeInbox,
        notifier: FakeNotifier,
        badges: FakeBadges,
        tokens: Arc<MemoryTokenStore>,
        dir: tempfile::TempDir,
        instance: Instance,
    }

    fn at(minute: u32) -> String {
        format!("2026-11-20T10:{:02}:00.000Z", minute % 60)
    }

    fn item(id: &str, minute: u32) -> InboxItem {
        InboxItem {
            id: id.to_owned(),
            state: ItemState::Open,
            seen_at: None,
            overflow: false,
            subject_ref: Some("T-1".to_owned()),
            created_at: at(minute),
            group_key: None,
        }
    }

    fn rig() -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let socket = FakeConnector::default();
        let inbox = FakeInbox::default();
        let notifier = FakeNotifier::default();
        let badges = FakeBadges::default();
        let tokens = Arc::new(MemoryTokenStore::new());
        tokens.set(ID, &Secret::new("pat-1".to_owned())).unwrap();
        let deps = Arc::new(Deps {
            connector: socket.clone(),
            inboxes: FakeFactory(inbox.clone(), Mutex::new(HashMap::new())),
            tokens: Arc::clone(&tokens),
            notifier: notifier.clone(),
            badges: badges.clone(),
            clock: FixedClock(Arc::new(AtomicI64::new(1_800_000_000_000_000))),
            store: NotifiedStore::new(dir.path().join("notified")),
            client: "test".to_owned(),
        });
        let instance = Instance {
            id: ID.to_owned(),
            name: "Work".to_owned(),
            origin: Origin::parse("https://work.example").unwrap(),
            last_used: 0,
            local: false,
        };
        Rig {
            deps,
            socket,
            inbox,
            notifier,
            badges,
            tokens,
            dir,
            instance,
        }
    }

    impl Rig {
        fn start(&self) -> (CancelHandle, tokio::task::JoinHandle<Exit>) {
            let (handle, token) = cancel_pair();
            let deps = Arc::clone(&self.deps);
            let instance = self.instance.clone();
            let task = tokio::spawn(async move { run(&deps, &instance, token, ZeroRandom).await });
            (handle, task)
        }
    }

    fn notice() -> Event {
        Event::Frame(Frame::Notify {
            kind: "inbox.item.created".to_owned(),
        })
    }

    /// Lets every task run until all are waiting on time (paused clock auto-advances by a little).
    async fn settle() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    // ---- tests

    #[tokio::test(start_paused = true)]
    async fn connect_sends_the_bearer_and_hello_reconciles_and_sets_the_badge_without_a_backlog_flood()
     {
        let rig = rig();
        rig.inbox.set(vec![item("old-1", 1), item("old-2", 2)]);
        let _tx = rig.socket.add();
        let (handle, task) = rig.start();
        settle().await;
        assert_eq!(rig.socket.connects(), 1);
        assert_eq!(
            *rig.socket.0.bearers.lock().unwrap(),
            vec!["Bearer pat-1".to_owned()]
        );
        let sent = rig.socket.sent();
        assert_eq!(sent.len(), 1);
        assert!(sent[0].contains("user:me") && !sent[0].contains("pat-1"));
        assert_eq!(
            rig.notifier.count(),
            0,
            "the existing backlog is not announced"
        );
        assert_eq!(rig.badges.get(), Some(2));
        handle.cancel();
        assert_eq!(task.await.unwrap(), Exit::Cancelled);
    }

    #[tokio::test(start_paused = true)]
    async fn a_notice_notifies_a_new_item_once_and_a_repeat_notice_nothing() {
        let rig = rig();
        rig.inbox.set(vec![item("old", 1)]);
        let tx = rig.socket.add();
        let (handle, task) = rig.start();
        settle().await;
        rig.inbox.set(vec![item("new", 5), item("old", 1)]);
        tx.send(notice()).unwrap();
        settle().await;
        assert_eq!(rig.notifier.count(), 1);
        let (instance, text, click) = rig.notifier.0.lock().unwrap()[0].clone();
        assert_eq!(instance, ID);
        assert_eq!(text.body, "New activity in Wrapt");
        assert_eq!(click.subject_ref.as_deref(), Some("T-1"));
        assert_eq!(rig.badges.get(), Some(2));
        tx.send(notice()).unwrap();
        settle().await;
        assert_eq!(
            rig.notifier.count(),
            1,
            "the same item is not announced twice"
        );
        handle.cancel();
        task.await.unwrap();
    }

    fn shown_titles(rig: &Rig) -> Vec<String> {
        rig.notifier
            .0
            .lock()
            .unwrap()
            .iter()
            .map(|(_, text, _)| text.title.clone())
            .collect()
    }

    #[tokio::test(start_paused = true)]
    async fn a_single_alert_shows_the_title_the_server_gave_and_a_generic_body() {
        let rig = rig();
        rig.inbox.set(vec![item("old", 1)]);
        rig.inbox.set_title("new", "Fix the login page");
        let tx = rig.socket.add();
        let (handle, task) = rig.start();
        settle().await;
        rig.inbox.set(vec![item("new", 5), item("old", 1)]);
        tx.send(notice()).unwrap();
        settle().await;
        assert_eq!(shown_titles(&rig), vec!["Fix the login page".to_owned()]);
        assert_eq!(
            rig.notifier.0.lock().unwrap()[0].1.body,
            "New activity in Wrapt"
        );
        assert_eq!(rig.inbox.title_calls(), vec!["new".to_owned()]);
        handle.cancel();
        task.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_title_read_shows_wrapt_and_still_notifies() {
        let rig = rig();
        rig.inbox.set(vec![item("old", 1)]);
        // No title registered for "new": the fake answers like a 404.
        let tx = rig.socket.add();
        let (handle, task) = rig.start();
        settle().await;
        rig.inbox.set(vec![item("new", 5), item("old", 1)]);
        tx.send(notice()).unwrap();
        settle().await;
        assert_eq!(shown_titles(&rig), vec!["Wrapt".to_owned()]);
        assert_eq!(rig.inbox.title_calls().len(), 1);
        handle.cancel();
        task.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_title_read_that_never_answers_gives_way_after_three_seconds() {
        let rig = rig();
        rig.inbox.set(vec![item("old", 1)]);
        rig.inbox.0.hang_titles.store(true, Ordering::SeqCst);
        let tx = rig.socket.add();
        let (handle, task) = rig.start();
        settle().await;
        rig.inbox.set(vec![item("new", 5), item("old", 1)]);
        tx.send(notice()).unwrap();
        settle().await;
        assert_eq!(rig.notifier.count(), 0, "still waiting for the title");
        assert_eq!(TITLE_TIMEOUT, Duration::from_secs(3));
        tokio::time::sleep(TITLE_TIMEOUT + Duration::from_millis(100)).await;
        assert_eq!(shown_titles(&rig), vec!["Wrapt".to_owned()]);
        handle.cancel();
        task.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_batch_never_asks_for_a_title() {
        let rig = rig();
        rig.inbox.set(vec![item("old", 1)]);
        for id in ["n1", "n2", "n3", "n4"] {
            rig.inbox.set_title(id, "Secret title");
        }
        let tx = rig.socket.add();
        let (handle, task) = rig.start();
        settle().await;
        rig.inbox.set(vec![
            item("n1", 5),
            item("n2", 6),
            item("n3", 7),
            item("n4", 8),
            item("old", 1),
        ]);
        tx.send(notice()).unwrap();
        settle().await;
        assert_eq!(shown_titles(&rig), vec!["Wrapt".to_owned()]);
        assert!(rig.inbox.title_calls().is_empty());
        handle.cancel();
        task.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn the_title_is_cleaned_before_it_is_shown() {
        let rig = rig();
        rig.inbox.set(vec![item("old", 1)]);
        rig.inbox
            .set_title("new", &format!("Bad\u{0}title\n{}", "x".repeat(400)));
        let tx = rig.socket.add();
        let (handle, task) = rig.start();
        settle().await;
        rig.inbox.set(vec![item("new", 5), item("old", 1)]);
        tx.send(notice()).unwrap();
        settle().await;
        let titles = shown_titles(&rig);
        assert_eq!(titles.len(), 1);
        assert!(titles[0].chars().count() <= 120);
        assert!(!titles[0].chars().any(char::is_control));
        handle.cancel();
        task.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_reconnect_reconciles_again_and_does_not_renotify() {
        let rig = rig();
        rig.inbox.set(vec![item("old", 1)]);
        let tx1 = rig.socket.add();
        let tx2 = rig.socket.add();
        let (handle, task) = rig.start();
        settle().await;
        rig.inbox.set(vec![item("new", 5), item("old", 1)]);
        tx1.send(notice()).unwrap();
        settle().await;
        assert_eq!(rig.notifier.count(), 1);
        // The socket drops; an item arrives while it is down.
        rig.inbox
            .set(vec![item("gap", 7), item("new", 5), item("old", 1)]);
        tx1.send(Event::Closed(Some(1012))).unwrap();
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert_eq!(rig.socket.connects(), 2);
        assert_eq!(rig.notifier.count(), 2, "only the item from the gap is new");
        tx2.send(notice()).unwrap();
        settle().await;
        assert_eq!(rig.notifier.count(), 2);
        handle.cancel();
        task.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_restart_with_the_same_notified_file_does_not_renotify() {
        let rig = rig();
        rig.inbox.set(vec![item("old", 1)]);
        let tx = rig.socket.add();
        let (handle, task) = rig.start();
        settle().await;
        rig.inbox.set(vec![item("new", 5), item("old", 1)]);
        tx.send(notice()).unwrap();
        settle().await;
        assert_eq!(rig.notifier.count(), 1);
        handle.cancel();
        task.await.unwrap();

        let _tx2 = rig.socket.add();
        let (handle, task) = rig.start();
        settle().await;
        assert_eq!(rig.notifier.count(), 1, "a restart announces nothing again");
        handle.cancel();
        task.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn close_4401_stops_without_retry_or_notification() {
        let rig = rig();
        rig.inbox.set(vec![item("old", 1)]);
        let tx = rig.socket.add();
        let _spare = rig.socket.add();
        let (_handle, task) = rig.start();
        settle().await;
        assert_eq!(rig.badges.get(), Some(1));
        tx.send(Event::Closed(Some(4401))).unwrap();
        assert_eq!(task.await.unwrap(), Exit::Unauthorized);
        tokio::time::sleep(Duration::from_secs(120)).await;
        assert_eq!(rig.socket.connects(), 1, "no retry");
        assert_eq!(rig.notifier.count(), 0);
        assert_eq!(rig.badges.get(), None, "its badge share is gone");
    }

    #[tokio::test(start_paused = true)]
    async fn a_refused_handshake_stops_too() {
        let rig = rig();
        rig.socket
            .0
            .queue
            .lock()
            .unwrap()
            .push_back(Err(FeedError::Unauthorized));
        let (_handle, task) = rig.start();
        assert_eq!(task.await.unwrap(), Exit::Unauthorized);
    }

    #[tokio::test(start_paused = true)]
    async fn a_missing_token_stops_at_once_and_after_a_drop() {
        let rig = rig();
        rig.tokens.delete(ID).unwrap();
        let (_h, task) = rig.start();
        assert_eq!(task.await.unwrap(), Exit::TokenGone);
        assert_eq!(rig.socket.connects(), 0);

        let tx = rig.socket.add();
        rig.tokens
            .set(ID, &Secret::new("pat-1".to_owned()))
            .unwrap();
        let (_h, task) = rig.start();
        settle().await;
        rig.tokens.delete(ID).unwrap();
        tx.send(Event::Closed(None)).unwrap();
        assert_eq!(task.await.unwrap(), Exit::TokenGone);
    }

    #[tokio::test(start_paused = true)]
    async fn a_replaced_token_stops_the_old_watcher_at_its_next_connect() {
        let rig = rig();
        let tx = rig.socket.add();
        let (_h, task) = rig.start();
        settle().await;
        rig.tokens
            .set(ID, &Secret::new("pat-2".to_owned()))
            .unwrap();
        tx.send(Event::Closed(Some(1012))).unwrap();
        assert_eq!(task.await.unwrap(), Exit::TokenChanged);
        assert_eq!(rig.socket.connects(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn an_unauthorized_read_stops_the_watcher() {
        let rig = rig();
        let tx = rig.socket.add();
        let (_h, task) = rig.start();
        settle().await;
        *rig.inbox.0.unauthorized.lock().unwrap() = true;
        tx.send(notice()).unwrap();
        assert_eq!(task.await.unwrap(), Exit::Unauthorized);
        assert_eq!(rig.badges.get(), None);
    }

    #[tokio::test(start_paused = true)]
    async fn cancellation_stops_promptly_also_while_waiting_to_reconnect() {
        let rig = rig();
        let (handle, task) = rig.start();
        settle().await;
        assert_eq!(rig.socket.connects(), 1, "the first attempt failed");
        handle.cancel();
        assert_eq!(task.await.unwrap(), Exit::Cancelled);
        let seen = rig.socket.connects();
        tokio::time::sleep(Duration::from_secs(120)).await;
        assert_eq!(rig.socket.connects(), seen);
    }

    #[tokio::test(start_paused = true)]
    async fn a_failing_list_keeps_the_connection_and_retries_without_a_notice() {
        let rig = rig();
        rig.inbox.set(vec![item("old", 1)]);
        let tx = rig.socket.add();
        let (handle, task) = rig.start();
        settle().await;
        rig.inbox.set(vec![item("new", 5), item("old", 1)]);
        rig.inbox.0.fail_list.store(1, Ordering::SeqCst);
        tx.send(notice()).unwrap();
        settle().await;
        assert_eq!(rig.notifier.count(), 0, "the failed pass changed nothing");
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert_eq!(
            rig.notifier.count(),
            1,
            "the retry found it, with no further notice"
        );
        assert_eq!(rig.socket.connects(), 1, "the connection stayed");
        handle.cancel();
        task.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_failing_counts_read_is_retried_the_same_way() {
        let rig = rig();
        rig.inbox.set(vec![item("old", 1)]);
        let tx = rig.socket.add();
        let (handle, task) = rig.start();
        settle().await;
        rig.inbox.set(vec![item("new", 5), item("old", 1)]);
        rig.inbox.0.fail_counts.store(2, Ordering::SeqCst);
        tx.send(notice()).unwrap();
        tokio::time::sleep(Duration::from_secs(10)).await;
        assert_eq!(rig.notifier.count(), 1);
        assert_eq!(rig.badges.get(), Some(2));
        handle.cancel();
        task.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_first_pass_persists_nothing() {
        let rig = rig();
        rig.inbox.0.fail_list.store(1, Ordering::SeqCst);
        let _tx = rig.socket.add();
        let (handle, task) = rig.start();
        settle().await;
        assert!(rig.deps.store.load(ID).fresh, "no file after a failed pass");
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert!(!rig.deps.store.load(ID).fresh, "the retry wrote it");
        handle.cancel();
        task.await.unwrap();
        drop(rig.dir);
    }

    #[tokio::test(start_paused = true)]
    async fn a_resync_reconciles_without_reconnecting() {
        let rig = rig();
        rig.inbox.set(vec![item("old", 1)]);
        let tx = rig.socket.add();
        let (handle, task) = rig.start();
        settle().await;
        rig.inbox.set(vec![item("new", 5), item("old", 1)]);
        tx.send(Event::Frame(Frame::Resync)).unwrap();
        settle().await;
        assert_eq!(rig.notifier.count(), 1);
        assert_eq!(rig.socket.connects(), 1);
        handle.cancel();
        task.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn the_timer_moves_the_badge_on_counts_alone_when_nothing_was_added() {
        let rig = rig();
        rig.inbox.set(vec![item("a", 1), item("b", 2)]);
        let _tx = rig.socket.add();
        let (handle, task) = rig.start();
        settle().await;
        assert_eq!(rig.badges.get(), Some(2));
        let lists = rig.inbox.lists();
        // Read in the web app: no socket notice, the unread count falls.
        rig.inbox.set_counts(2, 1);
        tokio::time::sleep(Duration::from_secs(61)).await;
        assert_eq!(rig.badges.get(), Some(1));
        assert_eq!(
            rig.inbox.lists(),
            lists,
            "counts only: the list was not read"
        );
        // And rises again with no notice: the list is read.
        rig.inbox
            .set(vec![item("c", 9), item("a", 1), item("b", 2)]);
        rig.inbox.set_counts(3, 2);
        tokio::time::sleep(Duration::from_secs(60)).await;
        assert_eq!(rig.badges.get(), Some(2));
        assert!(rig.inbox.lists() > lists);
        assert_eq!(
            rig.notifier.count(),
            1,
            "the item that appeared is announced"
        );
        handle.cancel();
        task.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_late_item_older_than_the_newest_known_is_announced() {
        let rig = rig();
        rig.inbox.set(vec![item("old", 5)]);
        let tx = rig.socket.add();
        let (handle, task) = rig.start();
        settle().await;
        // A delayed event: created_at (the event's occurred_at) is before the item known.
        rig.inbox.set(vec![item("late", 2), item("old", 5)]);
        tx.send(notice()).unwrap();
        settle().await;
        assert_eq!(rig.notifier.count(), 1);
        handle.cancel();
        task.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_counts_only_poll_does_not_cancel_the_retry_of_a_failed_list() {
        let rig = rig();
        rig.inbox.set(vec![item("old", 1)]);
        let tx = rig.socket.add();
        let (handle, task) = rig.start();
        settle().await;
        // The poll timer fires 60 s after the session started; the notice lands just before it,
        // so its retry (about 0.5 s later) is due after the poll.
        tokio::time::sleep(Duration::from_millis(59_700)).await;
        // A new item replaces the group representative: the counts do not change.
        rig.inbox.set(vec![item("new", 5)]);
        rig.inbox.set_counts(1, 1);
        rig.inbox.0.fail_list.store(1, Ordering::SeqCst);
        tx.send(notice()).unwrap();
        tokio::time::sleep(Duration::from_secs(10)).await;
        assert_eq!(
            rig.notifier.count(),
            1,
            "the retry survived the counts-only poll"
        );
        handle.cancel();
        task.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn the_app_ping_goes_out_every_thirty_seconds() {
        let rig = rig();
        let _tx = rig.socket.add();
        let (handle, task) = rig.start();
        settle().await;
        tokio::time::sleep(Duration::from_secs(95)).await;
        let pings = rig
            .socket
            .sent()
            .iter()
            .filter(|t| t.contains("ping"))
            .count();
        assert_eq!(pings, 3);
        handle.cancel();
        task.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_server_reconnect_request_is_honoured() {
        let rig = rig();
        let tx = rig.socket.add();
        let _tx2 = rig.socket.add();
        let (handle, task) = rig.start();
        settle().await;
        tx.send(Event::Frame(Frame::Reconnect { after_ms: 4000 }))
            .unwrap();
        tokio::time::sleep(Duration::from_millis(3900)).await;
        assert_eq!(rig.socket.connects(), 1);
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(rig.socket.connects(), 2);
        handle.cancel();
        task.await.unwrap();
    }

    include!("supervisor_tests.rs");

    // ---- OS3i review finding 4: a keychain error is not a missing token

    /// Wraps the memory store; `failing` makes every `get` fail like a locked keychain.
    struct FlakyTokens {
        inner: Arc<MemoryTokenStore>,
        failing: Arc<std::sync::atomic::AtomicBool>,
    }
    impl TokenStore for FlakyTokens {
        fn set(&self, id: &str, t: &Secret) -> Result<(), crate::tokens::TokenError> {
            self.inner.set(id, t)
        }
        fn get(&self, id: &str) -> Result<Option<Secret>, crate::tokens::TokenError> {
            if self.failing.load(Ordering::SeqCst) {
                return Err(crate::tokens::TokenError::Store("locked".to_owned()));
            }
            self.inner.get(id)
        }
        fn delete(&self, id: &str) -> Result<(), crate::tokens::TokenError> {
            self.inner.delete(id)
        }
    }

    type FlakyDeps =
        Deps<FakeConnector, FakeFactory, FlakyTokens, FakeNotifier, FakeBadges, FixedClock>;

    fn flaky_rig(rig: &Rig) -> (Arc<FlakyDeps>, Arc<std::sync::atomic::AtomicBool>) {
        let failing = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let deps = Arc::new(Deps {
            connector: rig.socket.clone(),
            inboxes: FakeFactory(rig.inbox.clone(), Mutex::new(HashMap::new())),
            tokens: FlakyTokens {
                inner: Arc::clone(&rig.tokens),
                failing: Arc::clone(&failing),
            },
            notifier: rig.notifier.clone(),
            badges: rig.badges.clone(),
            clock: FixedClock(Arc::new(AtomicI64::new(1_800_000_000_000_000))),
            store: NotifiedStore::new(rig.dir.path().join("notified")),
            client: "test".to_owned(),
        });
        (deps, failing)
    }

    #[tokio::test(start_paused = true)]
    async fn a_keychain_error_at_start_is_retried_not_treated_as_a_missing_token() {
        let rig = rig();
        let (deps, failing) = flaky_rig(&rig);
        failing.store(true, Ordering::SeqCst);
        let _tx = rig.socket.add();
        let (handle, token) = cancel_pair();
        let instance = rig.instance.clone();
        let task = tokio::spawn(async move { run(&deps, &instance, token, ZeroRandom).await });
        settle().await;
        assert!(!task.is_finished(), "an error is not TokenGone");
        failing.store(false, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_secs(40)).await;
        assert_eq!(
            rig.socket.connects(),
            1,
            "it connected once the keychain recovered"
        );
        handle.cancel();
        assert_eq!(task.await.unwrap(), Exit::Cancelled);
    }

    type FlakySupervisor = Supervisor<
        FakeConnector,
        FakeFactory,
        FlakyTokens,
        FakeNotifier,
        FakeBadges,
        FixedClock,
        ZeroRandom,
    >;

    #[tokio::test(start_paused = true)]
    async fn a_keychain_error_keeps_the_running_watcher() {
        let rig = rig();
        let (deps, failing) = flaky_rig(&rig);
        let _tx = rig.socket.add();
        let sup = FlakySupervisor::new(deps);
        let list = [rig.instance.clone()];
        sup.sync(&list);
        settle().await;
        assert_eq!(rig.socket.connects(), 1);
        failing.store(true, Ordering::SeqCst);
        sup.sync(&list);
        settle().await;
        assert_eq!(
            sup.active(),
            1,
            "the watcher stays through a keychain error"
        );
        failing.store(false, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_secs(40)).await;
        assert_eq!(sup.active(), 1);
        assert_eq!(rig.socket.connects(), 1, "and was not restarted");
        sup.stop_all().await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_keychain_error_during_sync_is_retried_until_the_watcher_starts() {
        let rig = rig();
        let (deps, failing) = flaky_rig(&rig);
        failing.store(true, Ordering::SeqCst);
        let _tx = rig.socket.add();
        let sup = FlakySupervisor::new(deps);
        sup.sync(std::slice::from_ref(&rig.instance));
        settle().await;
        assert_eq!(sup.active(), 0);
        failing.store(false, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_secs(40)).await;
        assert_eq!(
            rig.socket.connects(),
            1,
            "the retried sync started the watcher"
        );
        assert_eq!(sup.active(), 1);
        sup.stop_all().await;
    }
}
